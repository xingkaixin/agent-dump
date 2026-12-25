use crate::providers::error::ProviderError;
use crate::session::usage::{SessionUsage, UNKNOWN_MODEL, UsageTotals};
use crate::session::{Session, SessionData};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

pub type DiagnosticSink<'a> =
    dyn FnMut(RecoverableDiagnostic) -> crate::Result<()> + 'a;
pub type SearchRoots = Vec<(&'static str, PathBuf)>;
pub type SourceResolver =
    Box<dyn Fn() -> crate::Result<SearchRoots> + Send + Sync>;

pub enum RecoverableDiagnostic {
    JsonlRecordsSkipped {
        path: PathBuf,
        count: usize,
        lines: Vec<usize>,
    },
    MessageDataParseFailed(String),
    PartDataParseFailed(String),
    MessageConvertFailed(String),
    PiRecordConvertFailed {
        provider: &'static str,
        error: String,
    },
    TitleCacheFailed(String),
    TitleCacheEntriesSkipped {
        path: PathBuf,
        count: usize,
    },
}

pub struct ProviderInfo {
    pub name: &'static str,
    pub display_name: &'static str,
    pub scheme: &'static str,
    pub identifier_label: &'static str,
    pub uri_prefixes: &'static [&'static str],
}

pub struct SessionGroup {
    pub provider: &'static ProviderInfo,
    pub sessions: Vec<Session>,
}

pub enum RawExport {
    File(PathBuf),
    Session,
}

#[derive(Default)]
pub struct Discovery {
    pub available: bool,
    pub sessions: Vec<Session>,
    pub failures: Vec<SessionFailure>,
}

pub struct SessionFailure {
    pub source: String,
    pub error: crate::Error,
}

#[derive(Default)]
pub struct Lookup {
    pub session: Option<Session>,
    pub failures: Vec<SessionFailure>,
}

impl Lookup {
    pub const fn new(session: Option<Session>) -> Self {
        Self {
            session,
            failures: Vec::new(),
        }
    }
}

impl Discovery {
    pub const fn available(sessions: Vec<Session>) -> Self {
        Self {
            available: true,
            sessions,
            failures: Vec::new(),
        }
    }
}

/// Lookback window in days. Providers drop sessions created before a
/// `Created` cutoff. For `Updated` they may skip sources that cannot hold
/// activity after the cutoff, and the caller filters `updated_at`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Window {
    #[default]
    All,
    Created(i64),
    Updated(i64),
}

impl Window {
    pub const fn days(self) -> Option<i64> {
        match self {
            Self::All => None,
            Self::Created(days) | Self::Updated(days) => Some(days),
        }
    }

    pub const fn created_days(self) -> Option<i64> {
        match self {
            Self::Created(days) => Some(days),
            Self::All | Self::Updated(_) => None,
        }
    }
}

pub trait Provider: Send + Sync {
    fn discover(
        &mut self,
        window: Window,
        diagnostics: &mut DiagnosticSink<'_>,
    ) -> crate::Result<Discovery>;
    fn find(
        &mut self,
        id: &str,
        diagnostics: &mut DiagnosticSink<'_>,
    ) -> crate::Result<Lookup>;
    fn read(
        &self,
        session: &Session,
        zh: bool,
        diagnostics: &mut DiagnosticSink<'_>,
    ) -> crate::Result<SessionData>;
    fn source_root(&self) -> &Path;
    fn select_source(&mut self) -> crate::Result<Option<&Path>>;
    fn search_roots(&self) -> crate::Result<Vec<(&'static str, PathBuf)>>;

    fn protected_roots(&mut self) -> crate::Result<Vec<PathBuf>> {
        Ok(self
            .select_source()?
            .into_iter()
            .map(Path::to_owned)
            .collect())
    }

    fn change_sources(&self, session: &Session) -> Vec<PathBuf> {
        vec![session.source_path.clone()]
    }

    fn session_fingerprint(&self, _session: &Session) -> Option<String> {
        None
    }

    fn read_usages_bulk(
        &self,
        _sessions: &[&Session],
        _zh: bool,
        _diagnostics: &mut DiagnosticSink<'_>,
    ) -> Option<Vec<crate::Result<SessionUsage>>> {
        None
    }

    fn json_payload(&self, data: &SessionData) -> serde_json::Value {
        serde_json::to_value(data).unwrap()
    }

    fn write_json_payload(
        &self,
        data: &SessionData,
        summary: Option<&str>,
        writer: &mut dyn std::io::Write,
    ) -> crate::Result<()> {
        use serde::Serialize;
        #[derive(Serialize)]
        struct WithSummary<'a, T: ?Sized> {
            #[serde(flatten)]
            payload: &'a T,
            #[serde(skip_serializing_if = "Option::is_none")]
            summary: Option<&'a str>,
        }
        let mut serializer = serde_json::Serializer::with_formatter(
            writer,
            crate::compat::json::Formatter::default(),
        );
        if let Some(summary) = summary {
            WithSummary {
                payload: data,
                summary: Some(summary),
            }
            .serialize(&mut serializer)?;
        } else {
            data.serialize(&mut serializer)?;
        }
        Ok(())
    }

    fn supports_format(
        &self,
        _format: crate::output::formats::OutputFormat,
    ) -> bool {
        true
    }

    fn raw_export(&self, session: &Session) -> crate::Result<RawExport> {
        let path = &session.source_path;
        if !path.exists() {
            return Err(ProviderError::missing(
                ["raw session source is missing"; 2],
                path,
                Vec::new(),
                source_roots(self)?,
                vec![
                    [
                        "Confirm the original session file is still on this machine.",
                        "确认原始会话文件仍在本地。",
                    ],
                    [
                        "Re-run `agent-dump --list` to check whether the session is still visible.",
                        "重新运行 `agent-dump --list` 检查该会话是否仍可见。",
                    ],
                ],
            )
            .into());
        }
        if !path.is_file() {
            return Err(ProviderError::Diagnostic {
                summary: ["raw export is not supported for this session source";
                    2],
                details: vec![format!(
                    "source path: {}",
                    crate::storage::source_io::path_text(path)
                )],
                roots: Vec::new(),
                capability: Some(
                    ["session source is a directory, not a single raw file"; 2],
                ),
                next_steps: vec![
                    [
                        "Use `--format json` or `--format markdown` instead.",
                        "改用 `--format json` 或 `--format markdown`。",
                    ],
                    [
                        "If you need the original file, check whether this \
                         provider keeps a standalone raw file.",
                        "若需要原始文件，请检查该 provider 是否有独立 raw \
                         文件。",
                    ],
                ],
            }
            .into());
        }
        Ok(RawExport::File(path.clone()))
    }
}

pub fn source_roots(
    provider: &(impl Provider + ?Sized),
) -> crate::Result<Vec<String>> {
    Ok(provider
        .search_roots()?
        .into_iter()
        .map(|(label, path)| {
            format!("{label}: {}", crate::storage::source_io::path_text(&path))
        })
        .collect())
}

pub fn render_search_roots(
    info: &ProviderInfo,
    provider: &dyn Provider,
) -> Vec<String> {
    source_roots(provider)
        .unwrap_or_default()
        .into_iter()
        .map(|root| format!("{}: {root}", info.display_name))
        .collect()
}

pub(crate) struct MessageUsageSample {
    pub model: Option<String>,
    pub input_tokens: u64,
    pub output_tokens: u64,
    pub cache_read_tokens: u64,
    pub cache_write_tokens: u64,
    pub total_tokens: u64,
    pub cost_usd: Option<f64>,
}

fn normalized_model_name(raw: Option<&str>, fallback: &str) -> String {
    if let Some(model) = raw.map(str::trim).filter(|m| !m.is_empty()) {
        return model.to_owned();
    }
    let fallback = fallback.trim();
    if !fallback.is_empty() {
        return fallback.to_owned();
    }
    UNKNOWN_MODEL.to_owned()
}

pub(crate) fn build_session_usage(
    mut totals: UsageTotals,
    samples: &[MessageUsageSample],
    fallback_model: &str,
) -> SessionUsage {
    if totals.cache_read_tokens == 0 || totals.cache_write_tokens == 0 {
        let mut msg_read = 0_u64;
        let mut msg_write = 0_u64;
        for sample in samples {
            msg_read = msg_read.saturating_add(sample.cache_read_tokens);
            msg_write = msg_write.saturating_add(sample.cache_write_tokens);
        }
        if totals.cache_read_tokens == 0 {
            totals.cache_read_tokens = msg_read;
        }
        if totals.cache_write_tokens == 0 {
            totals.cache_write_tokens = msg_write;
        }
    }
    let session_has_cost = totals.has_recorded_cost();
    let mut by_model: BTreeMap<String, UsageTotals> = BTreeMap::new();
    let mut any_message_usage = false;
    for sample in samples {
        let cost = sample
            .cost_usd
            .filter(|value| value.is_finite() && *value >= 0.0)
            .and_then(|value| {
                if value > 0.0
                    || (session_has_cost
                        && (sample.total_tokens > 0
                            || sample.input_tokens > 0
                            || sample.output_tokens > 0))
                {
                    Some(value)
                } else {
                    None
                }
            });
        let entry = UsageTotals {
            messages: 1,
            input_tokens: sample.input_tokens,
            output_tokens: sample.output_tokens,
            cache_read_tokens: sample.cache_read_tokens,
            cache_write_tokens: sample.cache_write_tokens,
            total_tokens: sample.total_tokens,
            recorded_cost_usd: cost,
        };
        if !entry.has_any_tokens() && !entry.has_recorded_cost() {
            continue;
        }
        any_message_usage = true;
        let model =
            normalized_model_name(sample.model.as_deref(), fallback_model);
        by_model.entry(model).or_default().add_assign(&entry);
    }
    if !any_message_usage {
        let fallback = normalized_model_name(None, fallback_model);
        by_model.insert(fallback, totals.clone());
    } else if by_model.len() == 1
        && let Some((_, entry)) = by_model.iter_mut().next()
    {
        *entry = totals.clone();
    }
    SessionUsage { totals, by_model }
}
