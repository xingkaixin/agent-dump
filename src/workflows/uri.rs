use agent_dump_core::config::{AiConfig, Config, validate_ai};
use agent_dump_core::output::diagnostics::{self, Diagnostic};
use agent_dump_core::output::export;
use agent_dump_core::output::formats::OutputFormat;
use agent_dump_core::output::i18n::{t, terminal};
use agent_dump_core::output::render;
use agent_dump_core::providers::contract::{
    Provider, ProviderInfo, RawExport, render_search_roots,
};
use agent_dump_core::providers::registry;
use agent_dump_core::query::context;
use agent_dump_core::query::read as query_read;
use agent_dump_core::session::cache as session_cache;
use agent_dump_core::session::{Session, SessionData};
use agent_dump_core::storage::source_io::path_text;
use std::collections::VecDeque;
use std::io::Write;
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::sync::Arc;

pub enum ReadOperation {
    Prompt,
    Page(query_read::Request),
}

pub struct UriOperation {
    pub uri: String,
    pub head: bool,
    pub summary: bool,
    pub message: Option<String>,
    pub before: usize,
    pub after: usize,
    pub json: bool,
    pub read: Option<ReadOperation>,
    pub formats: Vec<OutputFormat>,
    pub output: Option<PathBuf>,
    pub export: export::ExportOptions,
}

pub enum RunOutcome {
    Succeeded,
    InvalidUri,
    SessionNotFound,
    LookupFailed,
    Failed,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct SourceStat {
    path: PathBuf,
    stat: session_cache::StatEntry,
}

fn snapshot_sources(paths: Vec<PathBuf>) -> Vec<SourceStat> {
    let mut sources = Vec::new();
    for path in paths {
        if sources
            .iter()
            .any(|source: &SourceStat| source.path == path)
        {
            continue;
        }
        let stat = session_cache::stat_path(&path);
        sources.push(SourceStat { path, stat });
    }
    sources
}

struct CachedSession {
    sources: Vec<SourceStat>,
    data: Arc<SessionData>,
    revision: String,
    bytes: usize,
}

struct CacheInsert {
    sources: Vec<SourceStat>,
    data: Arc<SessionData>,
    revision: String,
    incomplete: bool,
    has_warnings: bool,
}

pub struct SessionCache {
    entries: VecDeque<((String, String), Arc<CachedSession>)>,
    entry_limit: usize,
    byte_limit: usize,
}

impl Default for SessionCache {
    fn default() -> Self {
        Self::new(
            session_cache::DEFAULT_ENTRY_LIMIT,
            session_cache::RETAINED_BYTES,
        )
    }
}

impl SessionCache {
    pub const fn new(entry_limit: usize, byte_limit: usize) -> Self {
        Self {
            entries: VecDeque::new(),
            entry_limit,
            byte_limit,
        }
    }

    fn get(&mut self, scheme: &str, id: &str) -> Option<Arc<CachedSession>> {
        let position = self
            .entries
            .iter()
            .position(|((s, i), _)| s == scheme && i == id)?;
        let (key, entry) = self.entries.remove(position)?;
        let valid = !entry.sources.is_empty()
            && entry.sources.iter().all(|source| {
                session_cache::stat_path(&source.path) == source.stat
            });
        if valid {
            self.entries.push_back((key, Arc::clone(&entry)));
            Some(entry)
        } else {
            None
        }
    }

    fn evict(&mut self, scheme: &str, id: &str) {
        if let Some(position) = self
            .entries
            .iter()
            .position(|((s, i), _)| s == scheme && i == id)
        {
            self.entries.remove(position);
        }
    }

    fn total_bytes(&self) -> usize {
        self.entries.iter().map(|(_, entry)| entry.bytes).sum()
    }

    fn insert(&mut self, scheme: &str, id: &str, entry: CacheInsert) {
        self.evict(scheme, id);
        if self.entry_limit == 0
            || entry.sources.is_empty()
            || entry.incomplete
            || entry.has_warnings
        {
            return;
        }
        let bytes = session_cache::serialized_len(&entry.data);
        if bytes > self.byte_limit {
            return;
        }
        let cached = Arc::new(CachedSession {
            sources: entry.sources,
            data: entry.data,
            revision: entry.revision,
            bytes,
        });
        self.entries
            .push_back(((scheme.to_owned(), id.to_owned()), cached));
        while self.entries.len() > self.entry_limit
            || self.total_bytes() > self.byte_limit
        {
            self.entries.pop_front();
        }
    }
}

struct WarningTracker<'a, W: ?Sized> {
    inner: &'a mut W,
    wrote: bool,
}

impl<'a, W: ?Sized> WarningTracker<'a, W> {
    const fn new(inner: &'a mut W) -> Self {
        Self {
            inner,
            wrote: false,
        }
    }
}

impl<W: Write + ?Sized> Write for WarningTracker<'_, W> {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        if !buf.is_empty() {
            self.wrote = true;
        }
        self.inner.write(buf)
    }

    fn flush(&mut self) -> std::io::Result<()> {
        self.inner.flush()
    }
}

struct ResolvedTarget<'a, O, R> {
    info: &'a ProviderInfo,
    id: &'a str,
    open: O,
    revision: R,
}

pub fn run(
    operation: &UriOperation,
    zh: bool,
    out: &mut impl Write,
    warnings: &mut impl Write,
) -> crate::Result<bool> {
    Ok(matches!(
        run_classified(operation, zh, out, warnings)?,
        RunOutcome::Succeeded
    ))
}

pub fn run_classified(
    operation: &UriOperation,
    zh: bool,
    out: &mut impl Write,
    warnings: &mut impl Write,
) -> crate::Result<RunOutcome> {
    run_classified_inner(operation, None, zh, out, warnings)
}

pub fn run_classified_with_cache(
    operation: &UriOperation,
    cache: &mut SessionCache,
    zh: bool,
    out: &mut impl Write,
    warnings: &mut impl Write,
) -> crate::Result<RunOutcome> {
    run_classified_inner(operation, Some(cache), zh, out, warnings)
}

fn run_classified_inner(
    operation: &UriOperation,
    cache: Option<&mut SessionCache>,
    zh: bool,
    out: &mut impl Write,
    warnings: &mut impl Write,
) -> crate::Result<RunOutcome> {
    if !operation.json && operation.read.is_none() {
        return run_inner(operation, cache, zh, out, warnings);
    }
    let mut buffer = Vec::new();
    let outcome = run_inner(operation, cache, zh, &mut buffer, warnings)?;
    if matches!(outcome, RunOutcome::Succeeded) {
        out.write_all(&buffer)?;
    } else {
        warnings.write_all(&buffer)?;
    }
    Ok(outcome)
}

fn run_inner(
    operation: &UriOperation,
    cache: Option<&mut SessionCache>,
    zh: bool,
    out: &mut impl Write,
    warnings: &mut impl Write,
) -> crate::Result<RunOutcome> {
    let uri = &operation.uri;
    let Some((registration, id)) = registry::for_uri(uri) else {
        write!(
            out,
            "{}",
            Diagnostic::invalid_uri(uri, registry::uri_examples(), zh)
                .render(zh)
        )?;
        return Ok(RunOutcome::InvalidUri);
    };
    if matches!(&operation.read, Some(ReadOperation::Prompt)) {
        write!(out, "{}", super::read::prompt(uri, zh)?)?;
        return Ok(RunOutcome::Succeeded);
    }
    run_for_target(
        operation,
        ResolvedTarget {
            info: &registration.info,
            id,
            open: registration.open,
            revision: context::revision,
        },
        cache,
        zh,
        out,
        warnings,
    )
}

fn run_for_target<O, R>(
    operation: &UriOperation,
    target: ResolvedTarget<'_, O, R>,
    mut cache: Option<&mut SessionCache>,
    zh: bool,
    out: &mut impl Write,
    warnings: &mut impl Write,
) -> crate::Result<RunOutcome>
where
    O: FnOnce() -> Box<dyn Provider>,
    R: FnOnce(&SessionData) -> crate::Result<String>,
{
    let is_page = matches!(&operation.read, Some(ReadOperation::Page(_)));
    let is_context_print = !operation.head
        && operation.read.is_none()
        && operation.message.is_some()
        && operation.formats.contains(&OutputFormat::Print)
        && operation.formats.iter().all(|f| *f == OutputFormat::Print);
    if (is_page || is_context_print)
        && let Some(cached) = cache
            .as_deref_mut()
            .and_then(|c| c.get(target.info.scheme, target.id))
    {
        if let Some(ReadOperation::Page(request)) = &operation.read {
            let uri = format!("{}://{}", target.info.scheme, target.id);
            let page = query_read::page_with_revision(
                &uri,
                &cached.data,
                &cached.revision,
                request,
                zh,
            )?;
            super::read::write_page(&page, operation.json, false, zh, out)?;
            return Ok(RunOutcome::Succeeded);
        }
        if let Some(locator) = &operation.message {
            let range = context::window_with_revision(
                &cached.data,
                &cached.revision,
                locator,
                operation.before,
                operation.after,
                zh,
            )?;
            return Ok(
                if print_excerpt(
                    operation,
                    locator,
                    &cached.data,
                    range,
                    false,
                    zh,
                    out,
                )? {
                    RunOutcome::Succeeded
                } else {
                    RunOutcome::Failed
                },
            );
        }
    }

    let mut incomplete = false;
    let mut lookup_failed = false;
    let mut warning_tracker = WarningTracker::new(warnings);
    let Some((provider, session)) = find_with(
        target.info,
        target.open,
        target.id,
        &mut incomplete,
        &mut lookup_failed,
        zh,
        &mut warning_tracker,
    )?
    else {
        if let Some(cache) = cache {
            cache.evict(target.info.scheme, target.id);
        }
        let diagnostic = match registry::search_roots() {
            Ok(roots) => Diagnostic::missing_session(
                &operation.uri,
                target.info.scheme,
                target.id,
                roots,
                zh,
            ),
            Err(error) => Diagnostic::unexpected(error.as_ref(), zh),
        };
        write!(out, "{}", diagnostic.render(zh))?;
        return Ok(if lookup_failed {
            RunOutcome::LookupFailed
        } else {
            RunOutcome::SessionNotFound
        });
    };
    if let Some(diagnostic) = Diagnostic::unsupported_formats(
        target.info,
        provider.as_ref(),
        &operation.formats,
        zh,
    ) {
        write!(out, "{}", diagnostic.render(zh))?;
        return Ok(RunOutcome::Failed);
    }
    if operation.head {
        return Ok(
            if head(operation, target.info, &session, incomplete, zh, out)? {
                RunOutcome::Succeeded
            } else {
                RunOutcome::Failed
            },
        );
    }
    if let Some(ReadOperation::Page(request)) = &operation.read {
        let sources = cache
            .as_ref()
            .map(|_| snapshot_sources(provider.change_sources(&session)));
        let data = Arc::new(read(
            provider.as_ref(),
            &session,
            &mut incomplete,
            zh,
            &mut warning_tracker,
        )?);
        let revision = (target.revision)(&data)?;
        if let (Some(cache), Some(sources)) = (cache, sources) {
            cache.insert(
                target.info.scheme,
                target.id,
                CacheInsert {
                    sources,
                    data: Arc::clone(&data),
                    revision: revision.clone(),
                    incomplete,
                    has_warnings: warning_tracker.wrote,
                },
            );
        }
        let uri = format!("{}://{}", target.info.scheme, target.id);
        let page = query_read::page_with_revision(
            &uri, &data, &revision, request, zh,
        )?;
        super::read::write_page(&page, operation.json, incomplete, zh, out)?;
        return Ok(RunOutcome::Succeeded);
    }
    let Some(locator) = &operation.message else {
        return Ok(
            if export(
                operation,
                target.info,
                provider.as_ref(),
                &session,
                zh,
                out,
                &mut warning_tracker,
            )? {
                RunOutcome::Succeeded
            } else {
                RunOutcome::Failed
            },
        );
    };
    let Some(default_output) = default_output(operation, zh, out)? else {
        return Ok(RunOutcome::Failed);
    };
    let sources = (is_context_print && cache.is_some())
        .then(|| snapshot_sources(provider.change_sources(&session)));
    let data = Arc::new(read(
        provider.as_ref(),
        &session,
        &mut incomplete,
        zh,
        &mut warning_tracker,
    )?);
    let range = if let (Some(cache), Some(sources)) = (cache, sources) {
        let revision = (target.revision)(&data)?;
        cache.insert(
            target.info.scheme,
            target.id,
            CacheInsert {
                sources,
                data: Arc::clone(&data),
                revision: revision.clone(),
                incomplete,
                has_warnings: warning_tracker.wrote,
            },
        );
        context::window_with_revision(
            &data,
            &revision,
            locator,
            operation.before,
            operation.after,
            zh,
        )?
    } else {
        context::window(&data, locator, operation.before, operation.after, zh)?
    };
    if operation.formats.contains(&OutputFormat::Print) {
        return Ok(
            if print_excerpt(
                operation, locator, &data, range, incomplete, zh, out,
            )? {
                RunOutcome::Succeeded
            } else {
                RunOutcome::Failed
            },
        );
    }
    let canonical_uri = format!("{}://{}", target.info.scheme, session.id);
    let excerpt = export::Excerpt {
        uri: &canonical_uri,
        provider: target.info.name,
        session: &session,
        locator,
        data: &data,
        range,
        incomplete,
        options: operation.export,
    };
    let output =
        export::output_base(operation.output.as_deref(), &default_output)
            .join(target.info.name);
    Ok(
        if export_excerpt(&excerpt, &operation.formats, &output, zh, out)? {
            RunOutcome::Succeeded
        } else {
            RunOutcome::Failed
        },
    )
}

fn find_with(
    info: &ProviderInfo,
    open: impl FnOnce() -> Box<dyn Provider>,
    id: &str,
    incomplete: &mut bool,
    lookup_failed: &mut bool,
    zh: bool,
    warnings: &mut impl Write,
) -> crate::Result<Option<(Box<dyn Provider>, Session)>> {
    let mut provider = open();
    let found = provider.find(id, &mut |diagnostic| {
        *incomplete = true;
        writeln!(warnings, "{}", diagnostics::record_warning(&diagnostic, zh))?;
        Ok(())
    });
    match found {
        Ok(lookup) => {
            if lookup.session.is_none() && !lookup.failures.is_empty() {
                *lookup_failed = true;
            }
            for failure in &lookup.failures {
                *incomplete = true;
                writeln!(
                    warnings,
                    "{}",
                    diagnostics::session_warning(info, failure, zh)
                )?;
            }
            Ok(lookup.session.map(|session| (provider, session)))
        }
        Err(error) => {
            *lookup_failed = true;
            writeln!(
                warnings,
                "{}",
                diagnostics::lookup_warning(info, error.as_ref(), zh)
            )?;
            Ok(None)
        }
    }
}

fn read(
    provider: &dyn Provider,
    session: &Session,
    incomplete: &mut bool,
    zh: bool,
    warnings: &mut impl Write,
) -> crate::Result<SessionData> {
    provider.read(session, zh, &mut |diagnostic| {
        *incomplete = true;
        writeln!(warnings, "{}", diagnostics::record_warning(&diagnostic, zh))?;
        Ok(())
    })
}

fn head(
    operation: &UriOperation,
    info: &ProviderInfo,
    session: &Session,
    incomplete: bool,
    zh: bool,
    out: &mut impl Write,
) -> crate::Result<bool> {
    if operation.json {
        let mut record = super::machine::session_record(info, session);
        record["project"] = serde_json::json!(session.project);
        record["version"] = session.version.clone();
        record["subtargets"] = serde_json::json!(session.subtargets);
        serde_json::to_writer(
            &mut *out,
            &serde_json::json!({
                "schema_version": 1,
                "kind": "head",
                "status": if incomplete { "partial" } else { "ok" },
                "data": record
            }),
        )?;
        writeln!(out)?;
        return Ok(true);
    }
    write!(
        out,
        "{}",
        render::head(&operation.uri, session, info.display_name, zh)
    )?;
    Ok(true)
}

fn default_output(
    operation: &UriOperation,
    zh: bool,
    out: &mut impl Write,
) -> crate::Result<Option<String>> {
    if operation.output.is_some()
        || operation.formats.iter().all(|f| *f == OutputFormat::Print)
    {
        return Ok(Some(String::new()));
    }
    let config = Config::load()?;
    if let Err(error) = config.require_valid(zh) {
        writeln!(out, "{error}")?;
        return Ok(None);
    }
    Ok(Some(config.output()))
}

fn print_excerpt(
    operation: &UriOperation,
    locator: &str,
    data: &SessionData,
    range: Range<usize>,
    incomplete: bool,
    zh: bool,
    out: &mut impl Write,
) -> crate::Result<bool> {
    let uri = &operation.uri;
    if operation.json {
        let mut document =
            render::context_json(uri, locator, data, range, incomplete);
        if operation.export.redact {
            let _ = agent_dump_core::output::redact::redact_json_value(
                &mut document,
            );
        }
        serde_json::to_writer(&mut *out, &document)?;
        writeln!(out)?;
    } else {
        writeln!(
            out,
            "{}",
            t(
                "MESSAGE_CONTEXT_RANGE",
                zh,
                &[
                    ("start", (range.start + 1).to_string()),
                    ("end", range.end.to_string()),
                    ("total", data.messages.len().to_string())
                ]
            )
        )?;
        let context = render::context(uri, data, range);
        if operation.export.redact {
            let (redacted, _) =
                agent_dump_core::output::redact::redact_text(&context);
            writeln!(out, "{redacted}")?;
        } else {
            writeln!(out, "{context}")?;
        }
    }
    Ok(true)
}

fn export_excerpt(
    excerpt: &export::Excerpt<'_>,
    formats: &[OutputFormat],
    output: &Path,
    zh: bool,
    out: &mut impl Write,
) -> crate::Result<bool> {
    for format in formats {
        let exported = excerpt.write(*format, output)?;
        let message = if exported.redacted_secrets > 0 {
            terminal(
                "MESSAGE_CONTEXT_EXPORTED_REDACTED",
                zh,
                &[
                    ("format", format.name().into()),
                    ("path", path_text(&exported.path)),
                    ("count", exported.redacted_secrets.to_string()),
                ],
            )
        } else {
            terminal(
                "MESSAGE_CONTEXT_EXPORTED",
                zh,
                &[
                    ("format", format.name().into()),
                    ("path", path_text(&exported.path)),
                ],
            )
        };
        writeln!(out, "{message}")?;
    }
    Ok(true)
}

fn export(
    operation: &UriOperation,
    info: &ProviderInfo,
    provider: &dyn Provider,
    session: &Session,
    zh: bool,
    out: &mut impl Write,
    warnings: &mut impl Write,
) -> crate::Result<bool> {
    let Some(default_output) = default_output(operation, zh, out)? else {
        return Ok(false);
    };
    let uri = &operation.uri;
    let raw = provider.raw_export(session);
    let prepared = (operation
        .formats
        .iter()
        .any(|format| *format != OutputFormat::Raw)
        || matches!(raw, Ok(RawExport::Session)))
    .then(|| {
        provider
            .read(session, zh, &mut |diagnostic| {
                writeln!(
                    warnings,
                    "{}",
                    diagnostics::record_warning(&diagnostic, zh)
                )?;
                Ok(())
            })
            .map(std::sync::Arc::new)
    });
    let summary = if operation.summary {
        generate_summary(
            uri,
            &operation.formats,
            prepared.as_ref(),
            zh,
            out,
            warnings,
        )?
    } else {
        None
    };
    let read_failed = |error: &(dyn std::error::Error + 'static)| {
        Diagnostic::read_failed(error, render_search_roots(info, provider), zh)
            .render(zh)
    };
    let mut success = false;
    if operation.formats.contains(&OutputFormat::Print) {
        match prepared.as_ref().unwrap() {
            Ok(data) => {
                if operation.export.redact {
                    let transcript = render::transcript(uri, data);
                    let (redacted, _) =
                        agent_dump_core::output::redact::redact_text(
                            &transcript,
                        );
                    writeln!(out, "{redacted}")?;
                } else {
                    render::write_transcript(out, uri, data)?;
                    out.write_all(b"\n")?;
                }
                success = true;
            }
            Err(error) => write!(out, "{}", read_failed(error.as_ref()))?,
        }
    }
    let canonical_uri = format!("{}://{}", info.scheme, session.id);
    let target = export::SessionExport {
        provider,
        provider_name: info.name,
        canonical_uri: &canonical_uri,
        session,
        uri,
        data: prepared
            .as_ref()
            .and_then(|result| result.as_ref().ok())
            .map(std::convert::AsRef::as_ref),
        raw: &raw,
        options: operation.export,
    };
    let output =
        export::output_base(operation.output.as_deref(), &default_output)
            .join(info.name);
    for format in operation
        .formats
        .iter()
        .filter(|format| **format != OutputFormat::Print)
    {
        let needs_data = *format != OutputFormat::Raw
            || matches!(raw, Ok(RawExport::Session));
        let error = match (&raw, &prepared) {
            (Err(error), _) if *format == OutputFormat::Raw => Some(error),
            (_, Some(Err(error))) if needs_data => Some(error),
            _ => None,
        };
        if let Some(error) = error {
            write!(out, "{}", read_failed(error.as_ref()))?;
            continue;
        }
        match target.write(*format, &output, summary.as_deref()) {
            Ok(result) => {
                exported(
                    *format,
                    &result.path,
                    result.redacted_secrets,
                    summary.is_some(),
                    zh,
                    out,
                )?;
                success = true;
            }
            Err(error) => write!(out, "{}", read_failed(error.as_ref()))?,
        }
    }
    Ok(success)
}

fn exported(
    format: OutputFormat,
    path: &Path,
    redacted_secrets: usize,
    summary: bool,
    zh: bool,
    out: &mut impl Write,
) -> crate::Result<()> {
    let path = render::safe_line(&path_text(path));
    if format == OutputFormat::Json && summary {
        writeln!(
            out,
            "{}",
            terminal("URI_SUMMARY_APPLIED", zh, &[("path", path.clone())])
        )?;
    }
    let format = format.name();
    let message = if redacted_secrets > 0 {
        terminal(
            "URI_EXPORT_SAVED_REDACTED",
            zh,
            &[
                ("format", format.into()),
                ("path", path),
                ("count", redacted_secrets.to_string()),
            ],
        )
    } else {
        terminal(
            "URI_EXPORT_SAVED",
            zh,
            &[("format", format.into()), ("path", path)],
        )
    };
    writeln!(out, "{message}")?;
    Ok(())
}

fn generate_summary(
    uri: &str,
    formats: &[OutputFormat],
    prepared: Option<&crate::Result<std::sync::Arc<SessionData>>>,
    zh: bool,
    out: &mut impl Write,
    warnings: &mut impl Write,
) -> crate::Result<Option<String>> {
    if !formats.contains(&OutputFormat::Json) {
        writeln!(out, "{}", t("URI_SUMMARY_NO_JSON_WARNING", zh, &[]))?;
        return Ok(None);
    }
    let mut prepare = || -> crate::Result<Option<(AiConfig, String)>> {
        let config = Config::load()?;
        config.require_valid(zh)?;
        let ai = config.ai();
        let errors = validate_ai(ai.as_ref(), config.exists);
        if !errors.is_empty() {
            let key = if errors.contains(&"missing_file") {
                "URI_SUMMARY_CONFIG_MISSING_WARNING"
            } else if errors.contains(&"base_url_scheme") {
                "COLLECT_CONFIG_BAD_SCHEME"
            } else if errors.contains(&"base_url_plaintext_key") {
                "COLLECT_CONFIG_PLAINTEXT_KEY"
            } else {
                "URI_SUMMARY_CONFIG_INCOMPLETE_WARNING"
            };
            writeln!(
                out,
                "{}",
                terminal(key, zh, &[("fields", errors.join(","))])
            )?;
            return Ok(None);
        }
        let data = prepared
            .unwrap()
            .as_ref()
            .map_err(std::string::ToString::to_string)?;
        Ok(Some((
            ai.unwrap(),
            crate::collect::prompts::uri_summary(
                uri,
                &render::transcript(uri, data),
            ),
        )))
    };
    let (ai, prompt) = match prepare() {
        Ok(Some(prepared)) => prepared,
        Ok(None) => return Ok(None),
        Err(error) => {
            writeln!(
                out,
                "{}",
                terminal(
                    "URI_SUMMARY_PREPARATION_FAILED_WARNING",
                    zh,
                    &[("error", error.to_string())]
                )
            )?;
            return Ok(None);
        }
    };
    writeln!(warnings, "{}", t("URI_SUMMARY_LOADING", zh, &[]))?;
    let client = crate::collect::llm::Client::new(&ai, 90, 1);
    match crate::collect::llm::summary(&client, &prompt, zh) {
        Ok(summary) => Ok(Some(summary)),
        Err(error) => {
            writeln!(
                out,
                "{}",
                terminal(
                    "URI_SUMMARY_API_FAILED_WARNING",
                    zh,
                    &[("error", error.to_string())]
                )
            )?;
            Ok(None)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use agent_dump_core::providers::contract::{
        DiagnosticSink, Discovery, Lookup, RecoverableDiagnostic, SearchRoots,
        Window,
    };
    use agent_dump_core::session::timestamp::Timestamp;
    use agent_dump_core::session::{Message, Part, Stats};
    use std::sync::atomic::{AtomicUsize, Ordering};

    struct TestDir(PathBuf);

    impl TestDir {
        fn new() -> Self {
            let path = std::env::temp_dir()
                .join(format!("agent-dump-uri-test-{}", uuid::Uuid::new_v4()));
            std::fs::create_dir_all(&path).unwrap();
            Self(path)
        }

        fn path(&self) -> &Path {
            &self.0
        }
    }

    impl Drop for TestDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    static TEST_PROVIDER_INFO: ProviderInfo = ProviderInfo {
        name: "test",
        display_name: "Test",
        scheme: "test",
        identifier_label: "<id>",
        uri_prefixes: &[],
    };

    #[derive(Clone, Copy)]
    enum SourceMode {
        SingleFile,
        SqliteWal,
        Empty,
    }

    #[derive(Clone)]
    struct MockState {
        root: PathBuf,
        sources: SourceMode,
        warn_on_find: bool,
        warn_on_read: bool,
        find_calls: Arc<AtomicUsize>,
        read_calls: Arc<AtomicUsize>,
    }

    impl MockState {
        fn new(root: PathBuf) -> Self {
            Self {
                root,
                sources: SourceMode::SingleFile,
                warn_on_find: false,
                warn_on_read: false,
                find_calls: Arc::new(AtomicUsize::new(0)),
                read_calls: Arc::new(AtomicUsize::new(0)),
            }
        }
    }

    struct MockProvider(MockState);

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
            id: &str,
            diagnostics: &mut DiagnosticSink<'_>,
        ) -> crate::Result<Lookup> {
            self.0.find_calls.fetch_add(1, Ordering::SeqCst);
            let path = self.0.root.join(id);
            if !path.exists() {
                return Ok(Lookup::new(None));
            }
            if self.0.warn_on_find {
                diagnostics(RecoverableDiagnostic::TitleCacheFailed(
                    "mock find warning".into(),
                ))?;
            }
            let session = Session::new(
                id.into(),
                format!("title-{id}"),
                path,
                Timestamp::UNIX_EPOCH,
                Timestamp::UNIX_EPOCH,
            );
            Ok(Lookup::new(Some(session)))
        }

        fn read(
            &self,
            session: &Session,
            _: bool,
            diagnostics: &mut DiagnosticSink<'_>,
        ) -> crate::Result<SessionData> {
            self.0.read_calls.fetch_add(1, Ordering::SeqCst);
            if self.0.warn_on_read {
                diagnostics(RecoverableDiagnostic::JsonlRecordsSkipped {
                    path: session.source_path.clone(),
                    count: 1,
                    lines: vec![1],
                })?;
            }
            let mut content = std::fs::read_to_string(&session.source_path)?;
            if matches!(self.0.sources, SourceMode::SqliteWal) {
                let mut wal = session.source_path.as_os_str().to_owned();
                wal.push("-wal");
                let wal_path = PathBuf::from(wal);
                if wal_path.exists() {
                    content.push('\n');
                    content.push_str(&std::fs::read_to_string(&wal_path)?);
                }
            }
            let messages: Vec<_> = content
                .lines()
                .filter(|line| !line.is_empty())
                .enumerate()
                .map(|(index, line)| {
                    let role =
                        if index % 2 == 0 { "user" } else { "assistant" };
                    let ts = i64::try_from(index + 1).unwrap();
                    Message::new(
                        format!("m{}", index + 1),
                        role,
                        ts,
                        vec![Part::text(line.into(), ts)],
                    )
                })
                .collect();
            let stats = Stats {
                message_count: messages.len(),
                ..Stats::default()
            };
            Ok(session.payload(messages, stats))
        }

        fn change_sources(&self, session: &Session) -> Vec<PathBuf> {
            match self.0.sources {
                SourceMode::Empty => Vec::new(),
                SourceMode::SqliteWal => {
                    let mut wal = session.source_path.as_os_str().to_owned();
                    wal.push("-wal");
                    vec![session.source_path.clone(), wal.into()]
                }
                SourceMode::SingleFile => vec![session.source_path.clone()],
            }
        }

        fn source_root(&self) -> &Path {
            &self.0.root
        }

        fn select_source(&mut self) -> crate::Result<Option<&Path>> {
            Ok(Some(&self.0.root))
        }

        fn search_roots(&self) -> crate::Result<SearchRoots> {
            Ok(Vec::new())
        }
    }

    fn page_op(id: &str, request: query_read::Request) -> UriOperation {
        UriOperation {
            uri: format!("test://{id}"),
            head: false,
            summary: false,
            message: None,
            before: 3,
            after: 3,
            json: true,
            read: Some(ReadOperation::Page(request)),
            formats: Vec::new(),
            output: None,
            export: export::ExportOptions::default(),
        }
    }

    fn context_op(
        id: &str,
        locator: &str,
        before: usize,
        after: usize,
    ) -> UriOperation {
        UriOperation {
            uri: format!("test://{id}"),
            head: false,
            summary: false,
            message: Some(locator.into()),
            before,
            after,
            json: true,
            read: None,
            formats: vec![OutputFormat::Print],
            output: None,
            export: export::ExportOptions::default(),
        }
    }

    fn exec_mock(
        op: &UriOperation,
        id: &str,
        state: &MockState,
        revision_calls: &Arc<AtomicUsize>,
        cache: Option<&mut SessionCache>,
    ) -> crate::Result<(RunOutcome, Vec<u8>, Vec<u8>)> {
        let mut out = Vec::new();
        let mut warnings = Vec::new();
        let state_clone = state.clone();
        let rev_counter = Arc::clone(revision_calls);
        let outcome = run_for_target(
            op,
            ResolvedTarget {
                info: &TEST_PROVIDER_INFO,
                id,
                open: move || {
                    Box::new(MockProvider(state_clone)) as Box<dyn Provider>
                },
                revision: move |data: &SessionData| {
                    rev_counter.fetch_add(1, Ordering::SeqCst);
                    context::revision(data)
                },
            },
            cache,
            false,
            &mut out,
            &mut warnings,
        )?;
        Ok((outcome, out, warnings))
    }

    #[test]
    fn print_and_excerpt_redact_by_default_and_respect_no_redact() {
        let dir = TestDir::new();
        let secret = format!(
            "{}-{}",
            "sk-proj", "abcdefghijklmnopqrstuvwxyz0123456789ABCDEF"
        );
        let bearer = "Authorization: Bearer tok_9f8e7d6c5b4a3210fedcba";
        let session_path = dir.path().join("s-secret");
        std::fs::write(&session_path, format!("key {secret}\n{bearer}\n"))
            .unwrap();

        let state = MockState::new(dir.path().to_path_buf());
        let rev_calls = Arc::new(AtomicUsize::new(0));

        // Print mode redacts by default
        let mut op = UriOperation {
            uri: "test://s-secret".into(),
            head: false,
            summary: false,
            message: None,
            before: 3,
            after: 3,
            json: false,
            read: None,
            formats: vec![OutputFormat::Print],
            output: None,
            export: export::ExportOptions::default(),
        };
        let (outcome, out, _) =
            exec_mock(&op, "s-secret", &state, &rev_calls, None).unwrap();
        assert!(matches!(outcome, RunOutcome::Succeeded));
        let printed = String::from_utf8(out).unwrap();
        assert!(printed.contains("[REDACTED:openai-api-key]"));
        assert!(printed.contains("[REDACTED:bearer-token]"));
        assert!(!printed.contains(&secret));

        // Print mode with redact = false preserves original secrets
        op.export.redact = false;
        let (outcome, out, _) =
            exec_mock(&op, "s-secret", &state, &rev_calls, None).unwrap();
        assert!(matches!(outcome, RunOutcome::Succeeded));
        let plain = String::from_utf8(out).unwrap();
        assert!(plain.contains(&secret));
        assert!(plain.contains(bearer));

        // Read mode does not redact, and gives us a valid message locator
        let read_req = page_op(
            "s-secret",
            query_read::Request::Start(query_read::Options {
                limit: 2,
                order: query_read::Order::Asc,
                ..query_read::Options::default()
            }),
        );
        let (outcome, read_out, _) =
            exec_mock(&read_req, "s-secret", &state, &rev_calls, None).unwrap();
        assert!(matches!(outcome, RunOutcome::Succeeded));
        let page: serde_json::Value =
            serde_json::from_slice(&read_out).unwrap();
        assert!(
            page["data"]["messages"][0]["text"]
                .as_str()
                .unwrap()
                .contains(&secret)
        );
        let locator = page["data"]["messages"][0]["locator"]
            .as_str()
            .unwrap()
            .to_owned();

        // Excerpt file export reports redacted count in EN and ZH
        let out_dir = dir.path().join("exports");
        let ex_op = UriOperation {
            uri: "test://s-secret".into(),
            head: false,
            summary: false,
            message: Some(locator),
            before: 0,
            after: 1,
            json: false,
            read: None,
            formats: vec![OutputFormat::Markdown],
            output: Some(out_dir.clone()),
            export: export::ExportOptions::default(),
        };
        let (outcome, out, _) =
            exec_mock(&ex_op, "s-secret", &state, &rev_calls, None).unwrap();
        assert!(matches!(outcome, RunOutcome::Succeeded));
        let en_out = String::from_utf8(out).unwrap();
        assert!(en_out.contains("redacted 2 secrets"), "{en_out}");

        // Check Chinese reporting via exported()
        let mut zh_buf = Vec::new();
        exported(
            OutputFormat::Markdown,
            &out_dir.join("s-secret.md"),
            2,
            false,
            true,
            &mut zh_buf,
        )
        .unwrap();
        let zh_out = String::from_utf8(zh_buf).unwrap();
        assert!(zh_out.contains("已脱敏 2 处敏感信息"), "{zh_out}");
    }

    #[test]
    fn cache_hits_bypass_find_read_and_revision_across_pages_and_context() {
        let dir = TestDir::new();
        let session_path = dir.path().join("s1");
        std::fs::write(&session_path, "one\ntwo\nthree\nfour\nfive\n").unwrap();

        let state = MockState::new(dir.path().to_path_buf());
        let rev_calls = Arc::new(AtomicUsize::new(0));
        let mut cache = SessionCache::default();

        let start = page_op(
            "s1",
            query_read::Request::Start(query_read::Options {
                limit: 2,
                order: query_read::Order::Asc,
                ..query_read::Options::default()
            }),
        );
        let (outcome1, out1, warn1) =
            exec_mock(&start, "s1", &state, &rev_calls, Some(&mut cache))
                .unwrap();
        assert!(matches!(outcome1, RunOutcome::Succeeded));
        assert!(warn1.is_empty());
        let page1: serde_json::Value = serde_json::from_slice(&out1).unwrap();
        assert_eq!(page1["status"], "ok");
        assert_eq!(page1["has_more"], true);
        let cursor1 = page1["data"]["next_cursor"].as_str().unwrap().to_owned();
        let locator1 = page1["data"]["messages"][0]["locator"]
            .as_str()
            .unwrap()
            .to_owned();

        let cont1 = page_op("s1", query_read::Request::Continue(cursor1));
        let (outcome2, out2, _) =
            exec_mock(&cont1, "s1", &state, &rev_calls, Some(&mut cache))
                .unwrap();
        assert!(matches!(outcome2, RunOutcome::Succeeded));
        let page2: serde_json::Value = serde_json::from_slice(&out2).unwrap();
        let cursor2 = page2["data"]["next_cursor"].as_str().unwrap().to_owned();
        let locator3 = page2["data"]["messages"][0]["locator"]
            .as_str()
            .unwrap()
            .to_owned();

        let cont2 = page_op("s1", query_read::Request::Continue(cursor2));
        let (outcome3, out3, _) =
            exec_mock(&cont2, "s1", &state, &rev_calls, Some(&mut cache))
                .unwrap();
        assert!(matches!(outcome3, RunOutcome::Succeeded));
        let page3: serde_json::Value = serde_json::from_slice(&out3).unwrap();
        assert_eq!(page3["has_more"], false);
        assert_eq!(page3["data"]["messages"][0]["text"], "five");

        let ctx1_op = context_op("s1", &locator1, 0, 1);
        let (ctx1_outcome, ctx1_out, _) =
            exec_mock(&ctx1_op, "s1", &state, &rev_calls, Some(&mut cache))
                .unwrap();
        assert!(matches!(ctx1_outcome, RunOutcome::Succeeded));
        let ctx1: serde_json::Value =
            serde_json::from_slice(&ctx1_out).unwrap();
        assert_eq!(ctx1["data"]["start"], 1);
        assert_eq!(ctx1["data"]["end"], 2);

        let ctx2_op = context_op("s1", &locator3, 1, 1);
        let (ctx2_outcome, ctx2_out, _) =
            exec_mock(&ctx2_op, "s1", &state, &rev_calls, Some(&mut cache))
                .unwrap();
        assert!(matches!(ctx2_outcome, RunOutcome::Succeeded));
        let ctx2: serde_json::Value =
            serde_json::from_slice(&ctx2_out).unwrap();
        assert_eq!(ctx2["data"]["start"], 2);
        assert_eq!(ctx2["data"]["end"], 4);

        assert_eq!(state.find_calls.load(Ordering::SeqCst), 1);
        assert_eq!(state.read_calls.load(Ordering::SeqCst), 1);
        assert_eq!(rev_calls.load(Ordering::SeqCst), 1);

        // Verify parity with uncached execution.
        let uncached_state = MockState::new(dir.path().to_path_buf());
        let uncached_rev = Arc::new(AtomicUsize::new(0));
        let (_, uncached_page1, _) =
            exec_mock(&start, "s1", &uncached_state, &uncached_rev, None)
                .unwrap();
        let (_, uncached_ctx2, _) =
            exec_mock(&ctx2_op, "s1", &uncached_state, &uncached_rev, None)
                .unwrap();
        assert_eq!(out1, uncached_page1);
        assert_eq!(ctx2_out, uncached_ctx2);
    }

    #[test]
    fn file_and_wal_changes_invalidate_cache_and_surface_stale_tokens() {
        let dir = TestDir::new();
        let db_path = dir.path().join("s1");
        std::fs::write(&db_path, "first\nsecond\nthird\n").unwrap();

        let mut state = MockState::new(dir.path().to_path_buf());
        state.sources = SourceMode::SqliteWal;
        let rev_calls = Arc::new(AtomicUsize::new(0));
        let mut cache = SessionCache::default();

        let start = page_op(
            "s1",
            query_read::Request::Start(query_read::Options {
                limit: 1,
                order: query_read::Order::Asc,
                ..query_read::Options::default()
            }),
        );
        let (_, out1, _) =
            exec_mock(&start, "s1", &state, &rev_calls, Some(&mut cache))
                .unwrap();
        let page1: serde_json::Value = serde_json::from_slice(&out1).unwrap();
        let old_cursor =
            page1["data"]["next_cursor"].as_str().unwrap().to_owned();
        let old_locator = page1["data"]["messages"][0]["locator"]
            .as_str()
            .unwrap()
            .to_owned();

        // Creating the SQLite -wal file invalidates the cached session.
        let wal_path = dir.path().join("s1-wal");
        std::fs::write(&wal_path, "fourth-from-wal\n").unwrap();

        let stale_page_err = exec_mock(
            &page_op("s1", query_read::Request::Continue(old_cursor)),
            "s1",
            &state,
            &rev_calls,
            Some(&mut cache),
        )
        .err()
        .unwrap();
        assert_eq!(
            stale_page_err.to_string(),
            t("READ_CURSOR_STALE", false, &[])
        );
        assert_eq!(state.find_calls.load(Ordering::SeqCst), 2);
        assert_eq!(state.read_calls.load(Ordering::SeqCst), 2);
        assert_eq!(rev_calls.load(Ordering::SeqCst), 2);

        // Fresh entry is now cached; stale locator is rejected using fresh cache.
        let stale_ctx_err = exec_mock(
            &context_op("s1", &old_locator, 0, 0),
            "s1",
            &state,
            &rev_calls,
            Some(&mut cache),
        )
        .err()
        .unwrap();
        assert_eq!(
            stale_ctx_err.to_string(),
            t("MESSAGE_LOCATOR_STALE", false, &[])
        );
        assert_eq!(state.find_calls.load(Ordering::SeqCst), 2);

        // Modifying the main file invalidates the cache again.
        std::fs::write(&db_path, "first\nsecond\nthird\nmodified-main\n")
            .unwrap();
        let (_, out2, _) =
            exec_mock(&start, "s1", &state, &rev_calls, Some(&mut cache))
                .unwrap();
        let page2: serde_json::Value = serde_json::from_slice(&out2).unwrap();
        assert_eq!(page2["data"]["total_messages"], 5);
        assert_eq!(state.find_calls.load(Ordering::SeqCst), 3);

        // Deleting the session file invalidates the cache and returns SessionNotFound.
        std::fs::remove_file(&db_path).unwrap();
        let (missing_outcome, _, _) =
            exec_mock(&start, "s1", &state, &rev_calls, Some(&mut cache))
                .unwrap();
        assert!(matches!(missing_outcome, RunOutcome::SessionNotFound));
        assert_eq!(state.find_calls.load(Ordering::SeqCst), 4);
    }

    #[test]
    fn skips_caching_when_empty_change_sources_incomplete_or_warnings() {
        let dir = TestDir::new();
        std::fs::write(dir.path().join("s1"), "hello\nworld\n").unwrap();

        let start = page_op(
            "s1",
            query_read::Request::Start(query_read::Options::default()),
        );

        // 1. Empty change_sources
        let mut empty_state = MockState::new(dir.path().to_path_buf());
        empty_state.sources = SourceMode::Empty;
        let rev_calls = Arc::new(AtomicUsize::new(0));
        let mut cache = SessionCache::default();
        for _ in 0..2 {
            let (outcome, _, _) = exec_mock(
                &start,
                "s1",
                &empty_state,
                &rev_calls,
                Some(&mut cache),
            )
            .unwrap();
            assert!(matches!(outcome, RunOutcome::Succeeded));
        }
        assert_eq!(empty_state.find_calls.load(Ordering::SeqCst), 2);
        assert_eq!(empty_state.read_calls.load(Ordering::SeqCst), 2);
        assert_eq!(rev_calls.load(Ordering::SeqCst), 2);

        // 2. Warning during find (marks incomplete + emits warning)
        let mut warn_find = MockState::new(dir.path().to_path_buf());
        warn_find.warn_on_find = true;
        let rev_calls = Arc::new(AtomicUsize::new(0));
        let mut cache = SessionCache::default();
        for _ in 0..2 {
            let (outcome, out, warnings) = exec_mock(
                &start,
                "s1",
                &warn_find,
                &rev_calls,
                Some(&mut cache),
            )
            .unwrap();
            assert!(matches!(outcome, RunOutcome::Succeeded));
            assert!(!warnings.is_empty());
            let payload: serde_json::Value =
                serde_json::from_slice(&out).unwrap();
            assert_eq!(payload["status"], "partial");
        }
        assert_eq!(warn_find.find_calls.load(Ordering::SeqCst), 2);
        assert_eq!(warn_find.read_calls.load(Ordering::SeqCst), 2);

        // 3. Warning during read (marks incomplete + emits warning)
        let mut warn_read = MockState::new(dir.path().to_path_buf());
        warn_read.warn_on_read = true;
        let rev_calls = Arc::new(AtomicUsize::new(0));
        let mut cache = SessionCache::default();
        for _ in 0..2 {
            let (outcome, out, warnings) = exec_mock(
                &start,
                "s1",
                &warn_read,
                &rev_calls,
                Some(&mut cache),
            )
            .unwrap();
            assert!(matches!(outcome, RunOutcome::Succeeded));
            assert!(!warnings.is_empty());
            let payload: serde_json::Value =
                serde_json::from_slice(&out).unwrap();
            assert_eq!(payload["status"], "partial");
        }
        assert_eq!(warn_read.find_calls.load(Ordering::SeqCst), 2);
        assert_eq!(warn_read.read_calls.load(Ordering::SeqCst), 2);
    }

    #[test]
    fn enforces_lru_entry_limit_byte_budget_and_skips_oversized() {
        let dir = TestDir::new();
        for id in ["a", "b", "c"] {
            std::fs::write(dir.path().join(id), format!("message-{id}\n"))
                .unwrap();
        }

        // 1. Entry limit with LRU ordering
        let state = MockState::new(dir.path().to_path_buf());
        let rev_calls = Arc::new(AtomicUsize::new(0));
        let mut cache = SessionCache::new(2, session_cache::RETAINED_BYTES);

        let op_a = page_op(
            "a",
            query_read::Request::Start(query_read::Options::default()),
        );
        let op_b = page_op(
            "b",
            query_read::Request::Start(query_read::Options::default()),
        );
        let op_c = page_op(
            "c",
            query_read::Request::Start(query_read::Options::default()),
        );

        // Insert a, then b -> [a, b]
        exec_mock(&op_a, "a", &state, &rev_calls, Some(&mut cache)).unwrap();
        exec_mock(&op_b, "b", &state, &rev_calls, Some(&mut cache)).unwrap();
        // Touch a -> [b, a] (hit)
        exec_mock(&op_a, "a", &state, &rev_calls, Some(&mut cache)).unwrap();
        assert_eq!(state.find_calls.load(Ordering::SeqCst), 2);
        // Insert c -> evicts b -> [a, c]
        exec_mock(&op_c, "c", &state, &rev_calls, Some(&mut cache)).unwrap();
        assert_eq!(state.find_calls.load(Ordering::SeqCst), 3);
        // a is still cached (hit)
        exec_mock(&op_a, "a", &state, &rev_calls, Some(&mut cache)).unwrap();
        assert_eq!(state.find_calls.load(Ordering::SeqCst), 3);
        // b was evicted (miss)
        exec_mock(&op_b, "b", &state, &rev_calls, Some(&mut cache)).unwrap();
        assert_eq!(state.find_calls.load(Ordering::SeqCst), 4);

        // Measure serialized size of one entry
        let single_bytes = cache.entries.back().unwrap().1.bytes;
        assert!(single_bytes > 0);

        // 2. Byte budget eviction: budget fits 1 entry but not 2
        let state_budget = MockState::new(dir.path().to_path_buf());
        let rev_budget = Arc::new(AtomicUsize::new(0));
        let mut budget_cache =
            SessionCache::new(32, single_bytes + single_bytes / 2);
        exec_mock(
            &op_a,
            "a",
            &state_budget,
            &rev_budget,
            Some(&mut budget_cache),
        )
        .unwrap();
        exec_mock(
            &op_b,
            "b",
            &state_budget,
            &rev_budget,
            Some(&mut budget_cache),
        )
        .unwrap();
        assert_eq!(budget_cache.entries.len(), 1);
        // b is retained (hit)
        exec_mock(
            &op_b,
            "b",
            &state_budget,
            &rev_budget,
            Some(&mut budget_cache),
        )
        .unwrap();
        assert_eq!(state_budget.find_calls.load(Ordering::SeqCst), 2);
        // a was evicted by byte budget (miss)
        exec_mock(
            &op_a,
            "a",
            &state_budget,
            &rev_budget,
            Some(&mut budget_cache),
        )
        .unwrap();
        assert_eq!(state_budget.find_calls.load(Ordering::SeqCst), 3);

        // 3. Oversized entry is never retained
        let state_over = MockState::new(dir.path().to_path_buf());
        let rev_over = Arc::new(AtomicUsize::new(0));
        let mut tiny_cache = SessionCache::new(32, single_bytes - 1);
        exec_mock(&op_a, "a", &state_over, &rev_over, Some(&mut tiny_cache))
            .unwrap();
        assert!(tiny_cache.entries.is_empty());
        exec_mock(&op_a, "a", &state_over, &rev_over, Some(&mut tiny_cache))
            .unwrap();
        assert_eq!(state_over.find_calls.load(Ordering::SeqCst), 2);
    }
}
