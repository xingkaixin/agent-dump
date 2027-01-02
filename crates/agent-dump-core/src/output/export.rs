use sha2::{Digest, Sha256};
use std::fmt::Write as _;
use std::fs;
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};

const COPY_BUFFER_BYTES: usize = 128 * 1024;

fn filename(id: &str) -> crate::Result<String> {
    let normalized = id.replace('\\', "/");
    let name = normalized
        .rsplit('/')
        .find(|component| !component.is_empty() && *component != ".")
        .unwrap_or("");
    let reason = if matches!(name, "" | "." | "..") {
        Some("no usable filename component")
    } else if crate::output::render::has_unsafe_body_char(name)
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

pub fn readable_stem(
    session: &crate::session::Session,
) -> crate::Result<String> {
    let _ = filename(&session.id)?;
    let date = session.created_at.local_date();
    let slug = readable_slug(&session.title);
    let digest = Sha256::digest(session.id.as_bytes());
    let mut hash = String::with_capacity(16);
    for byte in &digest[..8] {
        write!(hash, "{byte:02x}")?;
    }
    // Use `~` before the 64-bit SHA-256 prefix so readable filenames stay
    // disjoint from default `filename(id)` outputs (which never emit `~`
    // in the middle of a literal ID, and prefix hashed fallback IDs with `~`).
    Ok(format!(
        "{:04}-{:02}-{:02}-{slug}~{hash}",
        date.year(),
        date.month(),
        date.day(),
    ))
}

fn session_stem(
    session: &crate::session::Session,
    readable_names: bool,
) -> crate::Result<String> {
    if readable_names {
        readable_stem(session)
    } else {
        filename(&session.id)
    }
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

fn copy_buffered(source: &Path, destination: &mut fs::File) -> io::Result<()> {
    let mut reader = fs::File::open(source)?;
    let mut buf = vec![0u8; COPY_BUFFER_BYTES];
    loop {
        let count = reader.read(&mut buf)?;
        if count == 0 {
            break;
        }
        destination.write_all(&buf[..count])?;
    }
    Ok(())
}

pub fn raw(
    session_id: &str,
    source: &Path,
    output: &Path,
) -> crate::Result<PathBuf> {
    write(output, session_id, ".raw.jsonl", |file| {
        if !crate::storage::zstd::compressed(source) {
            copy_buffered(source, file)?;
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
    pub fn write(
        &self,
        format: crate::output::formats::OutputFormat,
        output: &Path,
    ) -> crate::Result<PathBuf> {
        use crate::output::formats::OutputFormat;
        let stem = session_stem(self.session, self.options.readable_names)?;
        let suffix =
            format!(".messages-{}-{}", self.range.start + 1, self.range.end);
        match format {
            OutputFormat::Json => {
                let document = crate::output::render::context_json_document(
                    self.uri,
                    self.locator,
                    self.data,
                    self.range.clone(),
                    self.incomplete,
                );
                json_with_stem(
                    &stem,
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
                markdown_with_stem(
                    &stem,
                    &text,
                    output,
                    &format!("{suffix}.md"),
                )
            }
            OutputFormat::Html => {
                write_stem(output, &stem, &format!("{suffix}.html"), |file| {
                    let mut writer =
                        io::BufWriter::with_capacity(COPY_BUFFER_BYTES, file);
                    crate::output::html::write_excerpt(
                        &mut writer,
                        self.uri,
                        self.provider,
                        self.session,
                        self.data,
                        &crate::output::html::ExcerptMeta {
                            locator: self.locator,
                            range: self.range.clone(),
                            incomplete: self.incomplete,
                        },
                    )?;
                    writer.flush()?;
                    Ok(())
                })
            }
            OutputFormat::Raw | OutputFormat::Print => {
                Err("Context exports support only JSON, Markdown, and HTML"
                    .into())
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
        use crate::output::formats::OutputFormat;
        use crate::providers::contract::RawExport;
        let stem = session_stem(self.session, self.options.readable_names)?;
        match format {
            OutputFormat::Raw => match self.raw.as_ref().unwrap() {
                RawExport::File(source) => {
                    write_stem_in(dir, &stem, ".raw.jsonl", |file| {
                        if !crate::storage::zstd::compressed(source) {
                            copy_buffered(source, file)?;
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
                    write_stem_in(dir, &stem, ".raw.json", |file| {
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
            OutputFormat::Json => write_stem_in(dir, &stem, ".json", |file| {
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
                    write_stem_in(dir, &stem, ".md", |file| {
                        file.write_all(text.replace('\n', "\r\n").as_bytes())?;
                        Ok(())
                    })
                } else {
                    write_stem_in(dir, &stem, ".md", |file| {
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
            OutputFormat::Html => write_stem_in(dir, &stem, ".html", |file| {
                let mut writer =
                    io::BufWriter::with_capacity(COPY_BUFFER_BYTES, file);
                crate::output::html::write_session(
                    &mut writer,
                    self.canonical_uri,
                    self.provider_name,
                    self.session,
                    self.data.unwrap(),
                )?;
                writer.flush()?;
                Ok(())
            }),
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
    use crate::output::formats::OutputFormat;
    let suffix = match format {
        OutputFormat::Json => ".json",
        OutputFormat::Markdown => ".md",
        OutputFormat::Html => ".html",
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
    let stem = session_stem(session, readable_names)?;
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
    fn readable_stem_is_deterministic_unique_disjoint_and_safe() {
        let a = make_session("session-alpha", "Same Title");
        let b = make_session("session-beta", "Same Title");
        let stem_a = readable_stem(&a).unwrap();
        let stem_a_again = readable_stem(&a).unwrap();
        let stem_b = readable_stem(&b).unwrap();

        assert_eq!(stem_a, stem_a_again);
        assert_ne!(stem_a, stem_b);
        let date = a.created_at.local_date();
        let expected_prefix = format!(
            "{:04}-{:02}-{:02}-same-title~",
            date.year(),
            date.month(),
            date.day()
        );
        assert!(stem_a.starts_with(&expected_prefix), "{stem_a}");
        assert_eq!(stem_a.len(), expected_prefix.len() + 16);
        assert!(
            stem_a[expected_prefix.len()..]
                .bytes()
                .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))
        );

        // Real SHA-256 8-hex prefix collisions (`d8d1b584` and `378b7d2f`) stay
        // distinct under the 64-bit (`hash16`) suffix.
        let coll_a = make_session("sess-coll-24891", "Same Title");
        let coll_b = make_session("sess-coll-62922", "Same Title");
        assert_ne!(
            readable_stem(&coll_a).unwrap(),
            readable_stem(&coll_b).unwrap()
        );
        let long_a =
            make_session(&format!("ses_{}_43559", "a".repeat(510)), "Same");
        let long_b =
            make_session(&format!("ses_{}_126408", "a".repeat(510)), "Same");
        assert_ne!(
            readable_stem(&long_a).unwrap(),
            readable_stem(&long_b).unwrap()
        );

        // Disjoint namespace: even if another session's literal ID equals
        // `stem_a`, default `filename(&stem_a)` hashes it to `~<sha256>`.
        let default_for_same_literal = filename(&stem_a).unwrap();
        assert_ne!(default_for_same_literal, stem_a);
        assert!(default_for_same_literal.starts_with('~'));

        let reserved = make_session("con", "CON");
        let stem_reserved = readable_stem(&reserved).unwrap();
        assert!(stem_reserved.contains("-con~"));
        assert!(!stem_reserved.starts_with("con"));

        let bad = make_session("../escape", "Escape");
        assert!(readable_stem(&bad).is_ok());

        let invalid = make_session("..", "Dots");
        assert!(readable_stem(&invalid).is_err());

        let control = make_session("bad\x07id", "Control");
        assert!(readable_stem(&control).is_err());
    }

    #[test]
    fn raw_buffered_copy_preserves_multibuffer_bytes() {
        let dir = tempfile::tempdir().unwrap();
        let source = dir.path().join("source.jsonl");
        let out_dir = dir.path().join("exports");
        let payload: Vec<u8> = (0..(COPY_BUFFER_BYTES * 2 + 1234))
            .map(|i| u8::try_from(i % 251).unwrap())
            .collect();
        fs::write(&source, &payload).unwrap();

        let exported = raw("raw-buf-1", &source, &out_dir).unwrap();
        assert_eq!(fs::read(&exported).unwrap(), payload);
    }
}
