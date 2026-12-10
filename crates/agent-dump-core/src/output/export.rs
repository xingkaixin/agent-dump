use sha2::{Digest, Sha256};
use std::fmt::Write as _;
use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};

fn filename(id: &str) -> crate::Result<String> {
    let normalized = id.replace('\\', "/");
    let name = normalized
        .rsplit('/')
        .find(|component| !component.is_empty() && *component != ".")
        .unwrap_or("");
    let reason = if matches!(name, "" | "." | "..") {
        Some("no usable filename component")
    } else if crate::output::render::safe_body(name) != name
        || name.contains(['\t', '\n'])
    {
        Some("filename contains a control character")
    } else {
        None
    };
    if let Some(reason) = reason {
        return Err(crate::providers::error::ProviderError::Diagnostic {
            summary: ["session id cannot be used as an export filename"; 2],
            details: vec![
                format!("session id: {}", crate::compat::value::repr(&id.into())),
                format!("reason: {reason}"),
            ],
            roots: Vec::new(),
            capability: Some(["session id does not produce a safe filename"; 2]),
            next_steps: vec![[
                "Pick another session, or fix the session id in the provider data.",
                "选择其他会话，或修复 provider 数据中的 session id。",
            ]],
        }
        .into());
    }
    let edge = |c: char| {
        c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_' || c == '-'
    };
    let stem = name.split('.').next().unwrap_or("");
    let reserved = matches!(stem, "aux" | "con" | "nul" | "prn")
        || (1..=9)
            .any(|i| stem == format!("com{i}") || stem == format!("lpt{i}"));
    if id == name
        && id.len() <= 120
        && id.starts_with(edge)
        && id.ends_with(edge)
        && id.chars().all(|c| edge(c) || c == '.')
        && !reserved
    {
        Ok(id.to_owned())
    } else {
        let mut name = String::from("~");
        for byte in Sha256::digest(id.as_bytes()) {
            write!(name, "{byte:02x}")?;
        }
        Ok(name)
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ExportOptions {
    pub frontmatter: bool,
    pub readable_names: bool,
}

const MAX_READABLE_SLUG_LEN: usize = 48;

pub fn readable_slug(title: &str) -> String {
    let mut slug = String::with_capacity(MAX_READABLE_SLUG_LEN);
    let mut pending_dash = false;
    for ch in title.chars() {
        if ch.is_ascii_alphanumeric() {
            if pending_dash && !slug.is_empty() {
                if slug.len() >= MAX_READABLE_SLUG_LEN {
                    break;
                }
                slug.push('-');
            }
            if slug.len() >= MAX_READABLE_SLUG_LEN {
                break;
            }
            slug.push(ch.to_ascii_lowercase());
            pending_dash = false;
        } else if !slug.is_empty() {
            pending_dash = true;
        }
    }
    while slug.ends_with('-') {
        slug.pop();
    }
    if slug.is_empty() {
        "session".to_owned()
    } else {
        slug
    }
}

fn readable_stem_with_hash_bytes(
    session: &crate::session::Session,
    hash_bytes: usize,
) -> crate::Result<String> {
    let _ = filename(&session.id)?;
    let date = session.created_at.local_date();
    let slug = readable_slug(&session.title);
    let digest = Sha256::digest(session.id.as_bytes());
    let mut suffix = String::with_capacity(hash_bytes * 2);
    for byte in &digest[..hash_bytes] {
        write!(suffix, "{byte:02x}")?;
    }
    let stem = format!(
        "{:04}-{:02}-{:02}-{slug}-{suffix}",
        date.year(),
        date.month(),
        date.day(),
    );
    filename(&stem)
}

pub fn readable_stem(
    session: &crate::session::Session,
) -> crate::Result<String> {
    readable_stem_with_hash_bytes(session, 4)
}

pub fn readable_stem_long(
    session: &crate::session::Session,
) -> crate::Result<String> {
    readable_stem_with_hash_bytes(session, 16)
}

fn session_stem(
    session: &crate::session::Session,
    readable_names: bool,
    force_long: bool,
) -> crate::Result<String> {
    if !readable_names {
        filename(&session.id)
    } else if force_long {
        readable_stem_long(session)
    } else {
        readable_stem(session)
    }
}

#[derive(Clone, Copy)]
enum ExistingKind<'a> {
    Json,
    Markdown { frontmatter: bool },
    RawFile(&'a Path),
}

fn read_raw_source_bytes(source: &Path) -> crate::Result<Vec<u8>> {
    if !crate::storage::zstd::compressed(source) {
        return Ok(fs::read(source)?);
    }
    let (frames, _) = crate::storage::zstd::frames(&fs::read(source)?)
        .map_err(|error| format!("{}: {error}", source.display()))?;
    let total: usize = frames.iter().map(Vec::len).sum();
    let mut out = Vec::with_capacity(total);
    for frame in frames {
        out.extend_from_slice(&frame);
    }
    Ok(out)
}

fn raw_json_session_id(value: &serde_json::Value) -> Option<&str> {
    if value.get("type").and_then(serde_json::Value::as_str)
        == Some("session_meta")
        && let Some(id) = value
            .pointer("/payload/id")
            .and_then(serde_json::Value::as_str)
    {
        return Some(id);
    }
    if value.get("type").and_then(serde_json::Value::as_str) == Some("session")
        && let Some(id) = value.get("id").and_then(serde_json::Value::as_str)
    {
        return Some(id);
    }
    value
        .get("sessionId")
        .and_then(serde_json::Value::as_str)
        .or_else(|| value.get("session_id").and_then(serde_json::Value::as_str))
}

fn raw_file_session_id(bytes: &[u8]) -> Option<String> {
    let text = std::str::from_utf8(bytes).ok()?;
    for line in text.lines().filter(|line| !line.trim().is_empty()).take(16) {
        if let Ok(value) = serde_json::from_str::<serde_json::Value>(line)
            && let Some(id) = raw_json_session_id(&value)
            && !id.is_empty()
        {
            return Some(id.to_owned());
        }
    }
    if let Ok(value) = serde_json::from_slice::<serde_json::Value>(bytes)
        && let Some(id) = raw_json_session_id(&value)
        && !id.is_empty()
    {
        return Some(id.to_owned());
    }
    None
}

fn raw_file_belongs_to_session(
    existing: &[u8],
    expected: &[u8],
    session_id: &str,
    allow_append_prefix: bool,
) -> bool {
    if existing == expected {
        return true;
    }
    if let Some(found) = raw_file_session_id(existing) {
        return found == session_id;
    }
    // Only on an already-disambiguated 128-bit long32 path may an ID-less
    // append-only log (e.g. Kimi Code wire.jsonl) match by strict line prefix;
    // on short8 a byte prefix cannot prove session ownership.
    allow_append_prefix
        && !existing.is_empty()
        && expected.starts_with(existing)
        && (existing.ends_with(b"\n")
            || expected.get(existing.len()) == Some(&b'\n'))
}

fn existing_file_belongs_to_session(
    path: &Path,
    kind: ExistingKind<'_>,
    session: &crate::session::Session,
    canonical_uri: &str,
    uri: &str,
    long_stem_owner: bool,
) -> bool {
    match kind {
        ExistingKind::Json => {
            let Ok(bytes) = fs::read(path) else {
                return false;
            };
            let Ok(value) = serde_json::from_slice::<serde_json::Value>(&bytes)
            else {
                return false;
            };
            value.get("id").and_then(serde_json::Value::as_str)
                == Some(session.id.as_str())
                || value
                    .pointer("/data/uri")
                    .and_then(serde_json::Value::as_str)
                    == Some(canonical_uri)
        }
        ExistingKind::Markdown { .. } => {
            use std::io::Read;
            let Ok(file) = fs::File::open(path) else {
                return false;
            };
            let mut buf = Vec::new();
            if file.take(64 * 1024).read_to_end(&mut buf).is_err() {
                return false;
            }
            let text = String::from_utf8_lossy(&buf).replace("\r\n", "\n");
            if let Some(rest) = text.strip_prefix("---\n") {
                let expected_id = format!(
                    "id: {}",
                    crate::output::render::yaml_quote(&session.id)
                );
                let expected_uri = format!(
                    "uri: {}",
                    crate::output::render::yaml_quote(canonical_uri)
                );
                for line in rest.lines() {
                    if line == "---" {
                        break;
                    }
                    if line == expected_id || line == expected_uri {
                        return true;
                    }
                }
                return false;
            }
            let safe_canonical =
                crate::output::render::safe_line(canonical_uri);
            let safe_uri = crate::output::render::safe_line(uri);
            let canonical_exact = safe_canonical == canonical_uri;
            let uri_exact = safe_uri == uri;
            // On short8, refuse to claim ownership via a lossy/truncated `- URI:`
            // line. On a 128-bit long32 path, match the exact rendered URI line
            // so re-exporting the same >500-char session remains idempotent while
            // still rejecting foreign files with different URIs.
            let expected_canonical = (canonical_exact || long_stem_owner)
                .then(|| format!("- URI: `{safe_canonical}`"));
            let expected_uri = (uri_exact || long_stem_owner)
                .then(|| format!("- URI: `{safe_uri}`"));
            text.lines().take(8).any(|line| {
                expected_canonical.as_deref() == Some(line)
                    || expected_uri.as_deref() == Some(line)
            })
        }
        ExistingKind::RawFile(source) => {
            let Ok(existing) = fs::read(path) else {
                return false;
            };
            let Ok(expected) = read_raw_source_bytes(source) else {
                return false;
            };
            raw_file_belongs_to_session(
                &existing,
                &expected,
                &session.id,
                long_stem_owner,
            )
        }
    }
}

fn check_stem_conflict(
    dir: &OutputDir,
    stem: &str,
    checks: &[(String, ExistingKind<'_>)],
    session: &crate::session::Session,
    canonical_uri: &str,
    uri: &str,
    long_stem_owner: bool,
) -> Option<PathBuf> {
    for (suffix, kind) in checks {
        let destination = dir.directory.join(format!("{stem}{suffix}"));
        if destination.is_symlink() || !destination.is_file() {
            continue;
        }
        if !existing_file_belongs_to_session(
            &destination,
            *kind,
            session,
            canonical_uri,
            uri,
            long_stem_owner,
        ) {
            return Some(dir.output.join(format!("{stem}{suffix}")));
        }
    }
    None
}

fn long_stem_already_owned(
    dir: &OutputDir,
    long: &str,
    checks: &[(String, ExistingKind<'_>)],
    session: &crate::session::Session,
    canonical_uri: &str,
    uri: &str,
) -> bool {
    let mut probe: Vec<(&str, ExistingKind<'_>)> = checks
        .iter()
        .map(|(suffix, kind)| (suffix.as_str(), *kind))
        .collect();
    for (suffix, kind) in [
        (".json", ExistingKind::Json),
        (".md", ExistingKind::Markdown { frontmatter: false }),
        (".raw.json", ExistingKind::Json),
    ] {
        if !probe.iter().any(|(existing, _)| *existing == suffix) {
            probe.push((suffix, kind));
        }
    }
    probe.into_iter().any(|(suffix, kind)| {
        let path = dir.directory.join(format!("{long}{suffix}"));
        !path.is_symlink()
            && path.is_file()
            && existing_file_belongs_to_session(
                &path,
                kind,
                session,
                canonical_uri,
                uri,
                true,
            )
    })
}

fn resolve_readable_stem(
    dir: &OutputDir,
    session: &crate::session::Session,
    canonical_uri: &str,
    uri: &str,
    checks: &[(String, ExistingKind<'_>)],
    force_long: bool,
) -> crate::Result<String> {
    let long = readable_stem_long(session)?;
    let plain_md_uri_is_lossy = checks.iter().any(|(_, kind)| {
        matches!(kind, ExistingKind::Markdown { frontmatter: false })
    }) && (crate::output::render::safe_line(uri)
        != uri
        || crate::output::render::safe_line(canonical_uri) != canonical_uri);
    let sticky_long = long_stem_already_owned(
        dir,
        &long,
        checks,
        session,
        canonical_uri,
        uri,
    );
    if !force_long && !plain_md_uri_is_lossy && !sticky_long {
        let short = readable_stem(session)?;
        if check_stem_conflict(
            dir,
            &short,
            checks,
            session,
            canonical_uri,
            uri,
            false,
        )
        .is_none()
        {
            return Ok(short);
        }
    }
    if let Some(conflict) = check_stem_conflict(
        dir,
        &long,
        checks,
        session,
        canonical_uri,
        uri,
        true,
    ) {
        return Err(crate::providers::error::ProviderError::Cause {
            kind: "ExportPathCollisionError",
            message: format!(
                "output path already belongs to another session: {}",
                crate::storage::source_io::path_text(&conflict)
            ),
        }
        .into());
    }
    Ok(long)
}

pub struct OutputDir {
    output: PathBuf,
    directory: PathBuf,
    ensured: std::sync::OnceLock<()>,
}

impl OutputDir {
    pub fn prepare(output: &Path) -> crate::Result<Self> {
        let directory = std::path::absolute(output)?;
        if crate::providers::registry::inside_source(&directory)? {
            return Err(
                "Export output must be outside the Provider source directory"
                    .into(),
            );
        }
        Ok(Self {
            output: output.to_path_buf(),
            directory,
            ensured: std::sync::OnceLock::new(),
        })
    }

    fn ensure(&self) -> crate::Result<()> {
        if self.ensured.get().is_none() {
            crate::storage::private_files::ensure_directory(&self.output)?;
            let _ = self.ensured.set(());
        }
        Ok(())
    }
}

fn write_stem_in(
    dir: &OutputDir,
    stem: &str,
    suffix: &str,
    contents: impl FnOnce(&mut fs::File) -> crate::Result<()>,
) -> crate::Result<PathBuf> {
    let name = format!("{stem}{suffix}");
    let output_path = dir.output.join(&name);
    let destination = dir.directory.join(&name);
    if destination.is_symlink() {
        return Err("Export destination must not be a symlink".into());
    }
    dir.ensure()?;
    let mut temporary = tempfile::Builder::new()
        .prefix(&format!(".{name}."))
        .suffix(".tmp")
        .rand_bytes(8)
        .tempfile_in(&dir.directory)?;
    contents(temporary.as_file_mut())?;
    temporary.flush()?;
    crate::storage::private_files::sync(temporary.as_file())?;
    temporary.persist(&destination).map_err(|error| {
        crate::storage::source_io::Error::rename(
            error.file.path(),
            &output_path,
            &error.error,
        )
    })?;
    Ok(output_path)
}

fn write_in(
    dir: &OutputDir,
    session_id: &str,
    suffix: &str,
    contents: impl FnOnce(&mut fs::File) -> crate::Result<()>,
) -> crate::Result<PathBuf> {
    let stem = filename(session_id)?;
    write_stem_in(dir, &stem, suffix, contents)
}

fn write_stem(
    output: &Path,
    stem: &str,
    suffix: &str,
    contents: impl FnOnce(&mut fs::File) -> crate::Result<()>,
) -> crate::Result<PathBuf> {
    let dir = OutputDir::prepare(output)?;
    write_stem_in(&dir, stem, suffix, contents)
}

fn write(
    output: &Path,
    session_id: &str,
    suffix: &str,
    contents: impl FnOnce(&mut fs::File) -> crate::Result<()>,
) -> crate::Result<PathBuf> {
    let dir = OutputDir::prepare(output)?;
    write_in(&dir, session_id, suffix, contents)
}

pub fn json(
    session_id: &str,
    data: &impl serde::Serialize,
    output: &Path,
    suffix: &str,
) -> crate::Result<PathBuf> {
    let stem = filename(session_id)?;
    json_with_stem(&stem, data, output, suffix)
}

fn json_with_stem(
    stem: &str,
    data: &impl serde::Serialize,
    output: &Path,
    suffix: &str,
) -> crate::Result<PathBuf> {
    write_stem(output, stem, suffix, |file| {
        let mut writer = io::BufWriter::with_capacity(64 * 1024, file);
        data.serialize(&mut serde_json::Serializer::with_formatter(
            &mut writer,
            crate::compat::json::Formatter::default(),
        ))?;
        writer.flush()?;
        Ok(())
    })
}

pub fn markdown(
    session_id: &str,
    text: &str,
    output: &Path,
) -> crate::Result<PathBuf> {
    let stem = filename(session_id)?;
    markdown_with_stem(&stem, text, output, ".md")
}

fn markdown_with_stem(
    stem: &str,
    text: &str,
    output: &Path,
    suffix: &str,
) -> crate::Result<PathBuf> {
    write_stem(output, stem, suffix, |file| {
        if cfg!(windows) {
            file.write_all(text.replace('\n', "\r\n").as_bytes())?;
        } else {
            file.write_all(text.as_bytes())?;
        }
        Ok(())
    })
}

pub fn raw(
    session_id: &str,
    source: &Path,
    output: &Path,
) -> crate::Result<PathBuf> {
    write(output, session_id, ".raw.jsonl", |file| {
        if !crate::storage::zstd::compressed(source) {
            io::copy(&mut fs::File::open(source)?, file)?;
            return Ok(());
        }
        let (frames, _) = crate::storage::zstd::frames(&fs::read(source)?)
            .map_err(|error| format!("{}: {error}", source.display()))?;
        for frame in frames {
            file.write_all(&frame)?;
        }
        Ok(())
    })
}

pub struct Excerpt<'a> {
    pub uri: &'a str,
    pub provider: &'a str,
    pub session: &'a crate::session::Session,
    pub locator: &'a str,
    pub data: &'a crate::session::SessionData,
    pub range: std::ops::Range<usize>,
    pub incomplete: bool,
    pub options: ExportOptions,
}

impl Excerpt<'_> {
    pub fn resolve_stem(
        &self,
        formats: &[crate::output::formats::OutputFormat],
        output: &Path,
    ) -> crate::Result<String> {
        use crate::output::formats::OutputFormat;
        if !self.options.readable_names {
            return filename(&self.session.id);
        }
        let dir = OutputDir::prepare(output)?;
        let base_suffix =
            format!(".messages-{}-{}", self.range.start + 1, self.range.end);
        let checks: Vec<_> = formats
            .iter()
            .filter_map(|format| match format {
                OutputFormat::Json => {
                    Some((format!("{base_suffix}.json"), ExistingKind::Json))
                }
                OutputFormat::Markdown => Some((
                    format!("{base_suffix}.md"),
                    ExistingKind::Markdown {
                        frontmatter: self.options.frontmatter,
                    },
                )),
                OutputFormat::Raw | OutputFormat::Print => None,
            })
            .collect();
        resolve_readable_stem(
            &dir,
            self.session,
            self.uri,
            self.uri,
            &checks,
            false,
        )
    }

    pub fn write(
        &self,
        format: crate::output::formats::OutputFormat,
        output: &Path,
    ) -> crate::Result<PathBuf> {
        let stem = self.resolve_stem(&[format], output)?;
        self.write_with_stem(format, output, &stem)
    }

    pub fn write_with_stem(
        &self,
        format: crate::output::formats::OutputFormat,
        output: &Path,
        stem: &str,
    ) -> crate::Result<PathBuf> {
        use crate::output::formats::OutputFormat;
        let suffix =
            format!(".messages-{}-{}", self.range.start + 1, self.range.end);
        match format {
            OutputFormat::Json => {
                let document = crate::output::render::context_json(
                    self.uri,
                    self.locator,
                    self.data,
                    self.range.clone(),
                    self.incomplete,
                );
                json_with_stem(
                    stem,
                    &document,
                    output,
                    &format!("{suffix}.json"),
                )
            }
            OutputFormat::Markdown => {
                let body = crate::output::render::excerpt(
                    self.uri,
                    self.locator,
                    self.data,
                    self.range.clone(),
                    self.incomplete,
                );
                let text = if self.options.frontmatter {
                    let meta = crate::output::render::ExcerptFrontmatter {
                        locator: self.locator,
                        range: self.range.clone(),
                        incomplete: self.incomplete,
                    };
                    let mut full = crate::output::render::frontmatter(
                        self.uri,
                        self.provider,
                        self.session,
                        Some(&meta),
                    );
                    full.push_str(&body);
                    full
                } else {
                    body
                };
                markdown_with_stem(stem, &text, output, &format!("{suffix}.md"))
            }
            OutputFormat::Raw | OutputFormat::Print => {
                Err("Context exports support only JSON and Markdown".into())
            }
        }
    }
}

pub struct SessionExport<'a> {
    pub provider: &'a dyn crate::providers::contract::Provider,
    pub provider_name: &'a str,
    pub canonical_uri: &'a str,
    pub session: &'a crate::session::Session,
    pub uri: &'a str,
    pub data: Option<&'a crate::session::SessionData>,
    pub raw: &'a crate::Result<crate::providers::contract::RawExport>,
    pub options: ExportOptions,
}
impl SessionExport<'_> {
    pub fn resolve_stem(
        &self,
        dir: &OutputDir,
        formats: &[crate::output::formats::OutputFormat],
        force_long: bool,
    ) -> crate::Result<String> {
        use crate::output::formats::OutputFormat;
        use crate::providers::contract::RawExport;
        if !self.options.readable_names {
            return filename(&self.session.id);
        }
        let checks: Vec<_> = formats
            .iter()
            .filter_map(|format| match format {
                OutputFormat::Json => {
                    Some((".json".to_owned(), ExistingKind::Json))
                }
                OutputFormat::Markdown => Some((
                    ".md".to_owned(),
                    ExistingKind::Markdown {
                        frontmatter: self.options.frontmatter,
                    },
                )),
                OutputFormat::Raw => match self.raw {
                    Ok(RawExport::File(source)) => Some((
                        ".raw.jsonl".to_owned(),
                        ExistingKind::RawFile(source),
                    )),
                    Ok(RawExport::Session) => {
                        Some((".raw.json".to_owned(), ExistingKind::Json))
                    }
                    Err(_) => None,
                },
                OutputFormat::Print => None,
            })
            .collect();
        resolve_readable_stem(
            dir,
            self.session,
            self.canonical_uri,
            self.uri,
            &checks,
            force_long,
        )
    }

    pub fn write(
        &self,
        format: crate::output::formats::OutputFormat,
        output: &Path,
        summary: Option<&str>,
    ) -> crate::Result<PathBuf> {
        let dir = OutputDir::prepare(output)?;
        self.write_to(&dir, format, summary)
    }

    pub fn write_to(
        &self,
        dir: &OutputDir,
        format: crate::output::formats::OutputFormat,
        summary: Option<&str>,
    ) -> crate::Result<PathBuf> {
        let stem = self.resolve_stem(dir, &[format], false)?;
        self.write_to_with_stem(dir, format, summary, &stem)
    }

    pub fn write_to_with_stem(
        &self,
        dir: &OutputDir,
        format: crate::output::formats::OutputFormat,
        summary: Option<&str>,
        stem: &str,
    ) -> crate::Result<PathBuf> {
        use crate::output::formats::OutputFormat;
        use crate::providers::contract::RawExport;
        match format {
            OutputFormat::Raw => match self.raw.as_ref().unwrap() {
                RawExport::File(source) => {
                    write_stem_in(dir, stem, ".raw.jsonl", |file| {
                        if !crate::storage::zstd::compressed(source) {
                            io::copy(&mut fs::File::open(source)?, file)?;
                            return Ok(());
                        }
                        let (frames, _) =
                            crate::storage::zstd::frames(&fs::read(source)?)
                                .map_err(|error| {
                                    format!("{}: {error}", source.display())
                                })?;
                        for frame in frames {
                            file.write_all(&frame)?;
                        }
                        Ok(())
                    })
                }
                RawExport::Session => {
                    write_stem_in(dir, stem, ".raw.json", |file| {
                        let mut writer =
                            io::BufWriter::with_capacity(64 * 1024, file);
                        serde::Serialize::serialize(
                            self.data.unwrap(),
                            &mut serde_json::Serializer::with_formatter(
                                &mut writer,
                                crate::compat::json::Formatter::default(),
                            ),
                        )?;
                        writer.flush()?;
                        Ok(())
                    })
                }
            },
            OutputFormat::Json => write_stem_in(dir, stem, ".json", |file| {
                let mut writer = io::BufWriter::with_capacity(64 * 1024, file);
                self.provider.write_json_payload(
                    self.data.unwrap(),
                    summary,
                    &mut writer,
                )?;
                writer.flush()?;
                Ok(())
            }),
            OutputFormat::Markdown => {
                let header = self.options.frontmatter.then(|| {
                    crate::output::render::frontmatter(
                        self.canonical_uri,
                        self.provider_name,
                        self.session,
                        None,
                    )
                });
                if cfg!(windows) {
                    let mut text = header.unwrap_or_default();
                    text.push_str(&crate::output::render::transcript(
                        self.uri,
                        self.data.unwrap(),
                    ));
                    write_stem_in(dir, stem, ".md", |file| {
                        file.write_all(text.replace('\n', "\r\n").as_bytes())?;
                        Ok(())
                    })
                } else {
                    write_stem_in(dir, stem, ".md", |file| {
                        let mut writer =
                            io::BufWriter::with_capacity(64 * 1024, file);
                        if let Some(frontmatter) = &header {
                            writer.write_all(frontmatter.as_bytes())?;
                        }
                        crate::output::render::write_transcript(
                            &mut writer,
                            self.uri,
                            self.data.unwrap(),
                        )?;
                        writer.flush()?;
                        Ok(())
                    })
                }
            }
            OutputFormat::Print => unreachable!(),
        }
    }
}

pub fn output_base(explicit: Option<&Path>, configured: &str) -> PathBuf {
    explicit.filter(|p| !p.as_os_str().is_empty()).map_or_else(
        || {
            if explicit.is_none() && !configured.is_empty() {
                configured.into()
            } else {
                "sessions".into()
            }
        },
        Path::to_path_buf,
    )
}

pub fn target(
    session: &crate::session::Session,
    output: &Path,
    format: crate::output::formats::OutputFormat,
    raw: Option<&crate::providers::contract::RawExport>,
    readable_names: bool,
) -> crate::Result<PathBuf> {
    target_with_disambiguation(
        session,
        output,
        format,
        raw,
        readable_names,
        false,
    )
}

pub fn target_with_disambiguation(
    session: &crate::session::Session,
    output: &Path,
    format: crate::output::formats::OutputFormat,
    raw: Option<&crate::providers::contract::RawExport>,
    readable_names: bool,
    force_long: bool,
) -> crate::Result<PathBuf> {
    use crate::output::formats::OutputFormat;
    let suffix = match format {
        OutputFormat::Json => ".json",
        OutputFormat::Markdown => ".md",
        OutputFormat::Raw => {
            if matches!(
                raw,
                Some(crate::providers::contract::RawExport::Session)
            ) {
                ".raw.json"
            } else {
                ".raw.jsonl"
            }
        }
        OutputFormat::Print => unreachable!(),
    };
    let stem = session_stem(session, readable_names, force_long)?;
    Ok(output.join(format!("{stem}{suffix}")))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::session::Session;
    use crate::session::timestamp::Timestamp;

    fn make_session(id: &str, title: &str) -> Session {
        let ts = "2026-01-15T12:00:00Z".parse::<Timestamp>().unwrap();
        Session::new(id.into(), title.into(), PathBuf::new(), ts, ts)
    }

    #[test]
    fn readable_slug_normalizes_caps_and_falls_back() {
        assert_eq!(readable_slug("Fix Auth Timeout!!"), "fix-auth-timeout");
        assert_eq!(
            readable_slug("  Hello / World: v2.1  "),
            "hello-world-v2-1"
        );
        assert_eq!(readable_slug(""), "session");
        assert_eq!(readable_slug("   ---   "), "session");
        assert_eq!(readable_slug("中文标题"), "session");
        assert_eq!(readable_slug("con"), "con");

        let long = format!("{} tail", "a".repeat(60));
        let slug = readable_slug(&long);
        assert_eq!(slug.len(), 48);
        assert!(!slug.ends_with('-'));

        let dash_at_boundary = format!("{}-tail", "a".repeat(47));
        let slug = readable_slug(&dash_at_boundary);
        assert_eq!(slug, "a".repeat(47));
        assert!(!slug.ends_with('-'));
    }

    #[test]
    fn readable_stem_is_deterministic_unique_and_safe() {
        let a = make_session("session-alpha", "Same Title");
        let b = make_session("session-beta", "Same Title");
        let stem_a = readable_stem(&a).unwrap();
        let stem_a_again = readable_stem(&a).unwrap();
        let stem_b = readable_stem(&b).unwrap();

        assert_eq!(stem_a, stem_a_again);
        assert_ne!(stem_a, stem_b);
        let date = a.created_at.local_date();
        let expected_prefix = format!(
            "{:04}-{:02}-{:02}-same-title-",
            date.year(),
            date.month(),
            date.day()
        );
        assert!(stem_a.starts_with(&expected_prefix));
        assert_eq!(stem_a.len(), expected_prefix.len() + 8);
        assert!(
            stem_a[expected_prefix.len()..]
                .bytes()
                .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))
        );

        let reserved = make_session("con", "CON");
        let stem_reserved = readable_stem(&reserved).unwrap();
        assert!(stem_reserved.contains("-con-"));
        assert!(!stem_reserved.starts_with("con"));

        let bad = make_session("../escape", "Escape");
        assert!(readable_stem(&bad).is_ok());

        let invalid = make_session("..", "Dots");
        assert!(readable_stem(&invalid).is_err());

        let control = make_session("bad\x07id", "Control");
        assert!(readable_stem(&control).is_err());
    }

    #[test]
    fn readable_stem_disambiguates_true_short8_hash_collisions() {
        // Verified real SHA-256 8-hex prefix collision (`d8d1b584`).
        let a = make_session("sess-coll-24891", "Same Title");
        let b = make_session("sess-coll-62922", "Same Title");
        let short_a = readable_stem(&a).unwrap();
        let short_b = readable_stem(&b).unwrap();
        assert_eq!(short_a, short_b);
        assert!(short_a.ends_with("-d8d1b584"), "{short_a}");

        let long_a = readable_stem_long(&a).unwrap();
        let long_b = readable_stem_long(&b).unwrap();
        assert_ne!(long_a, long_b);
        assert!(long_a.starts_with(&short_a));
        assert!(long_b.starts_with(&short_b));

        let temp = tempfile::tempdir().unwrap();
        let dir = OutputDir::prepare(temp.path()).unwrap();
        let md_checks = vec![(
            ".md".to_owned(),
            ExistingKind::Markdown { frontmatter: false },
        )];
        let json_checks = vec![(".json".to_owned(), ExistingKind::Json)];

        // Exporting A first takes short8.
        let stem_a = resolve_readable_stem(
            &dir,
            &a,
            "codex://sess-coll-24891",
            "codex://sess-coll-24891",
            &md_checks,
            false,
        )
        .unwrap();
        assert_eq!(stem_a, short_a);
        let file_a = dir.directory.join(format!("{stem_a}.md"));
        fs::write(
            &file_a,
            "# Session Dump\n\n- URI: `codex://sess-coll-24891`\n",
        )
        .unwrap();

        // Re-exporting A is idempotent on short8.
        let stem_a_again = resolve_readable_stem(
            &dir,
            &a,
            "codex://sess-coll-24891",
            "codex://sess-coll-24891",
            &md_checks,
            false,
        )
        .unwrap();
        assert_eq!(stem_a_again, short_a);

        // Exporting colliding B disambiguates deterministically to long32.
        let stem_b = resolve_readable_stem(
            &dir,
            &b,
            "codex://sess-coll-62922",
            "codex://sess-coll-62922",
            &md_checks,
            false,
        )
        .unwrap();
        assert_eq!(stem_b, long_b);

        // Sticky long32: if long_a already exists and belongs to A, subsequent
        // single export stays on long_a instead of creating short8.
        let temp_sticky = tempfile::tempdir().unwrap();
        let dir_sticky = OutputDir::prepare(temp_sticky.path()).unwrap();
        fs::write(
            dir_sticky.directory.join(format!("{long_a}.md")),
            "# Session Dump\n\n- URI: `codex://sess-coll-24891`\n",
        )
        .unwrap();
        assert_eq!(
            resolve_readable_stem(
                &dir_sticky,
                &a,
                "codex://sess-coll-24891",
                "codex://sess-coll-24891",
                &md_checks,
                false,
            )
            .unwrap(),
            long_a
        );

        // Foreign file occupying long_b (e.g. another session exported by
        // literal ID) must NOT be claimed or overwritten by B.
        let temp_foreign = tempfile::tempdir().unwrap();
        let dir_foreign = OutputDir::prepare(temp_foreign.path()).unwrap();
        fs::write(
            dir_foreign.directory.join(format!("{long_b}.md")),
            format!(
                "---\nuri: \"codex://{long_b}\"\nid: \"{long_b}\"\n---\n\n# Session Dump\n"
            ),
        )
        .unwrap();
        assert_eq!(
            resolve_readable_stem(
                &dir_foreign,
                &b,
                "codex://sess-coll-62922",
                "codex://sess-coll-62922",
                &md_checks,
                false,
            )
            .unwrap(),
            short_b
        );
        fs::write(
            dir_foreign.directory.join(format!("{short_b}.md")),
            "# Session Dump\n\n- URI: `codex://sess-coll-24891`\n",
        )
        .unwrap();
        assert!(
            resolve_readable_stem(
                &dir_foreign,
                &b,
                "codex://sess-coll-62922",
                "codex://sess-coll-62922",
                &md_checks,
                false,
            )
            .is_err()
        );

        // Lossy >500-char IDs sharing short8 (`378b7d2f`) use long32 for plain
        // Markdown (no frontmatter), while lossless JSON still uses short8.
        let long_id_a = format!("ses_{}_43559", "a".repeat(510));
        let long_id_b = format!("ses_{}_126408", "a".repeat(510));
        let la = make_session(&long_id_a, "Same Title");
        let lb = make_session(&long_id_b, "Same Title");
        assert_eq!(readable_stem(&la).unwrap(), readable_stem(&lb).unwrap());
        assert_eq!(
            resolve_readable_stem(
                &dir_sticky,
                &la,
                &format!("opencode://{long_id_a}"),
                &format!("opencode://{long_id_a}"),
                &json_checks,
                false,
            )
            .unwrap(),
            readable_stem(&la).unwrap()
        );
        let resolved_la = resolve_readable_stem(
            &dir_sticky,
            &la,
            &format!("opencode://{long_id_a}"),
            &format!("opencode://{long_id_a}"),
            &md_checks,
            false,
        )
        .unwrap();
        let resolved_lb = resolve_readable_stem(
            &dir_sticky,
            &lb,
            &format!("opencode://{long_id_b}"),
            &format!("opencode://{long_id_b}"),
            &md_checks,
            false,
        )
        .unwrap();
        assert_eq!(resolved_la, readable_stem_long(&la).unwrap());
        assert_eq!(resolved_lb, readable_stem_long(&lb).unwrap());
        assert_ne!(resolved_la, resolved_lb);

        // ID-less raw log prefix on short8 must NOT claim ownership of another session.
        assert!(!raw_file_belongs_to_session(
            b"{\"type\":\"msg\",\"text\":\"hi\"}\n",
            b"{\"type\":\"msg\",\"text\":\"hi\"}\n{\"type\":\"msg\",\"text\":\"more\"}\n",
            "sess-b",
            false,
        ));
        assert!(raw_file_belongs_to_session(
            b"{\"type\":\"msg\",\"text\":\"hi\"}\n",
            b"{\"type\":\"msg\",\"text\":\"hi\"}\n{\"type\":\"msg\",\"text\":\"more\"}\n",
            "sess-b",
            true,
        ));
    }
}
