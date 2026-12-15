use crate::providers::contract::{Discovery, Lookup, SessionFailure, Window};
use crate::providers::discovery_cache::{
    CacheCandidate, DiscoveryCache, Fingerprinter,
};
use crate::session::Session;
use crate::session::timestamp::Timestamp;
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use walkdir::WalkDir;

pub struct SourceRoots {
    pub base: Option<PathBuf>,
    resolve: Box<dyn Fn() -> crate::Result<Located> + Send + Sync>,
    owned: PathBuf,
    fallback: PathBuf,
}

pub struct Located {
    pub owner: PathBuf,
    pub sessions: PathBuf,
    pub label: &'static str,
}

#[derive(Default)]
pub struct SourceFiles {
    pub paths: Vec<PathBuf>,
    pub failures: Vec<SessionFailure>,
}

pub fn environment_root(
    variable: &str,
    default: &str,
) -> crate::Result<PathBuf> {
    if variable != "HOME"
        && let Some(path) = environment_path(variable)?
    {
        return Ok(path);
    }
    Ok(home()?.join(default))
}

pub fn environment_value(variable: &str) -> Option<OsString> {
    let value = std::env::var_os(variable)?;
    let value = match value.to_str() {
        Some(text) => OsString::from(text.trim()),
        None => value,
    };
    (!value.is_empty()).then_some(value)
}

pub fn environment_path(variable: &str) -> crate::Result<Option<PathBuf>> {
    let Some(value) = environment_value(variable) else {
        return Ok(None);
    };
    Ok(Some(match value.to_str() {
        Some(text) => expand_home(text)?,
        None => PathBuf::from(value),
    }))
}

pub fn expand_home(text: &str) -> crate::Result<PathBuf> {
    if text == "~" {
        return home();
    }
    Ok(
        match text.strip_prefix("~/").or_else(|| text.strip_prefix("~\\")) {
            Some(rest) => home()?.join(rest),
            None => PathBuf::from(text),
        },
    )
}

pub fn home() -> crate::Result<PathBuf> {
    let home = if cfg!(windows) {
        std::env::var_os("USERPROFILE").or_else(|| {
            let mut drive = std::env::var_os("HOMEDRIVE")?;
            drive.push(std::env::var_os("HOMEPATH")?);
            Some(drive)
        })
    } else {
        std::env::var_os("HOME")
    }
    .ok_or("Could not determine home directory")?;
    Ok(PathBuf::from(home))
}

impl SourceRoots {
    #[cfg(test)]
    pub fn fixed(
        root: PathBuf,
        suffix: &'static str,
        fallback: impl Into<PathBuf>,
        label: &'static str,
    ) -> Self {
        Self::new(move || Ok(root.clone()), suffix, fallback, label)
    }

    pub fn new(
        root: impl Fn() -> crate::Result<PathBuf> + Send + Sync + 'static,
        suffix: &'static str,
        fallback: impl Into<PathBuf>,
        label: &'static str,
    ) -> Self {
        Self::located(
            move || {
                let owner = root()?;
                Ok(Located {
                    sessions: owner.join(suffix),
                    owner,
                    label,
                })
            },
            fallback,
        )
    }

    pub fn located(
        resolve: impl Fn() -> crate::Result<Located> + Send + Sync + 'static,
        fallback: impl Into<PathBuf>,
    ) -> Self {
        let fallback = fallback.into();
        Self {
            base: None,
            resolve: Box::new(resolve),
            owned: fallback.clone(),
            fallback,
        }
    }

    pub fn configured_root(&self) -> crate::Result<PathBuf> {
        Ok((self.resolve)()?.owner)
    }

    pub fn search_roots(&self) -> crate::Result<Vec<(&'static str, PathBuf)>> {
        let located = (self.resolve)()?;
        Ok(vec![
            (located.label, located.sessions),
            ("local development fallback", self.fallback.clone()),
        ])
    }

    pub fn owned(&self) -> &Path {
        &self.owned
    }

    pub fn select(&mut self) -> crate::Result<Option<&Path>> {
        if self.base.is_none() {
            let Located {
                owner: root,
                sessions: primary,
                ..
            } = (self.resolve)()?;
            self.base = [&primary, &self.fallback]
                .into_iter()
                .find(|path| path.exists())
                .cloned();
            if self.base.as_ref() == Some(&primary) {
                self.owned = root;
            }
        }
        Ok(self.base.is_some().then_some(self.owned.as_path()))
    }

    pub fn files(
        &mut self,
        depth: Option<usize>,
        accept: impl Fn(&Path, &Path) -> bool,
    ) -> crate::Result<SourceFiles> {
        self.select()?;
        let Some(base) = &self.base else {
            return Ok(SourceFiles::default());
        };
        files(base, depth, accept)
    }
}

pub fn files(
    base: &Path,
    depth: Option<usize>,
    accept: impl Fn(&Path, &Path) -> bool,
) -> crate::Result<SourceFiles> {
    if !base.exists() {
        return Ok(SourceFiles::default());
    }
    let mut walker = WalkDir::new(base);
    if let Some(depth) = depth {
        walker = walker.max_depth(depth);
    }
    let mut files = SourceFiles::default();
    for entry in walker {
        match entry {
            Ok(entry) => {
                if !entry.file_type().is_dir() && accept(entry.path(), base) {
                    files.paths.push(entry.into_path());
                }
            }
            Err(error) if error.depth() > 0 => {
                files.failures.push(SessionFailure {
                    source: crate::storage::source_io::path_text(
                        error.path().unwrap_or(base),
                    ),
                    error: error.into(),
                });
            }
            Err(error) => return Err(error.into()),
        }
    }
    Ok(files)
}

enum Probe {
    Pruned,
    Candidate(CacheCandidate),
    Uncached,
}

fn probe(
    path: &Path,
    prune_mtime: bool,
    since: Option<Timestamp>,
    fingerprinter: &Fingerprinter,
) -> Probe {
    let Ok(metadata) = path.metadata() else {
        return Probe::Uncached;
    };
    if prune_mtime && let Some(since) = since {
        let Some(modified) = metadata
            .modified()
            .ok()
            .and_then(|time| Timestamp::try_from(time).ok())
        else {
            return Probe::Uncached;
        };
        if modified < since {
            return Probe::Pruned;
        }
    }
    fingerprinter
        .fingerprint(path, &metadata)
        .map_or(Probe::Uncached, Probe::Candidate)
}

pub fn discover<S: Send>(
    provider: &'static str,
    files: SourceFiles,
    window: Window,
    prune_mtime: bool,
    scan: impl Fn(&Path) -> crate::Result<S> + Sync,
    parse: impl FnMut(&Path, S, Option<Timestamp>) -> crate::Result<Option<Session>>,
) -> crate::Result<Discovery> {
    let cache = (!files.paths.is_empty())
        .then(|| DiscoveryCache::open_for_paths(&files.paths))
        .flatten();
    discover_with_cache(
        provider,
        files,
        window,
        prune_mtime,
        cache,
        scan,
        parse,
    )
}

pub fn discover_uncached<S: Send>(
    files: SourceFiles,
    window: Window,
    prune_mtime: bool,
    scan: impl Fn(&Path) -> crate::Result<S> + Sync,
    parse: impl FnMut(&Path, S, Option<Timestamp>) -> crate::Result<Option<Session>>,
) -> crate::Result<Discovery> {
    discover_with_cache("", files, window, prune_mtime, None, scan, parse)
}

pub fn discover_with_cache<S: Send>(
    provider: &'static str,
    files: SourceFiles,
    window: Window,
    prune_mtime: bool,
    mut cache: Option<DiscoveryCache>,
    scan: impl Fn(&Path) -> crate::Result<S> + Sync,
    mut parse: impl FnMut(
        &Path,
        S,
        Option<Timestamp>,
    ) -> crate::Result<Option<Session>>,
) -> crate::Result<Discovery> {
    let since = window.days().map(Timestamp::days_ago).transpose()?;
    let cutoff = since.filter(|_| window.created_days().is_some());
    let SourceFiles { paths, failures } = files;
    let mut discovery = Discovery {
        available: !paths.is_empty(),
        failures,
        ..Discovery::default()
    };
    if paths.is_empty() {
        return Ok(discovery);
    }

    if let Some(cache) = cache.as_mut() {
        let mut fingerprinter = Fingerprinter::prepare(provider, &paths);
        let mut hits: Vec<Option<Session>> = vec![None; paths.len()];
        let mut misses: Vec<(usize, Option<CacheCandidate>)> = Vec::new();
        let read_ok = cache
            .with_reader(|reader| {
                let mut handle = |idx: usize, probed: Probe| match probed {
                    Probe::Pruned => {}
                    Probe::Candidate(cand) => {
                        if let Some(session) =
                            reader.get(provider, &cand.key, &cand.fingerprint)
                        {
                            if cutoff.is_none_or(|cutoff| {
                                session.created_at >= cutoff
                            }) {
                                hits[idx] = Some(session);
                            }
                        } else {
                            misses.push((idx, Some(cand)));
                        }
                    }
                    Probe::Uncached => misses.push((idx, None)),
                };
                if paths.len() >= 64 {
                    let indexed: Vec<(usize, &Path)> = paths
                        .iter()
                        .enumerate()
                        .map(|(idx, path)| (idx, path.as_path()))
                        .collect();
                    let _ = crate::parallel::ordered(
                        &indexed,
                        |&(idx, path)| {
                            (
                                idx,
                                probe(path, prune_mtime, since, &fingerprinter),
                            )
                        },
                        |(idx, probed)| {
                            handle(idx, probed);
                            Ok(())
                        },
                    );
                } else {
                    for (idx, path) in paths.iter().enumerate() {
                        let probed =
                            probe(path, prune_mtime, since, &fingerprinter);
                        handle(idx, probed);
                    }
                }
            })
            .is_some();

        if read_ok {
            if !misses.is_empty() {
                let mut pending_writes: Vec<(String, String, String)> =
                    Vec::new();
                crate::parallel::ordered(
                    &misses,
                    |miss| {
                        let (idx, ref cand) = *miss;
                        let path = paths[idx].as_path();
                        let scanned = (|| {
                            if cand.is_none()
                                && prune_mtime
                                && let Some(since) = since
                                && Timestamp::try_from(
                                    path.metadata()?.modified()?,
                                )? < since
                            {
                                return Ok(None);
                            }
                            scan(path).map(Some)
                        })();
                        (miss, scanned)
                    },
                    |(&(idx, ref cand), scanned)| {
                        let path = paths[idx].as_path();
                        match scanned.and_then(|scanned| {
                            scanned.map_or(Ok(None), |scanned| {
                                parse(path, scanned, cutoff)
                            })
                        }) {
                            Ok(Some(session)) => {
                                if let Some(cand) = cand
                                    && fingerprinter.is_cacheable(cand)
                                    && let Ok(json) =
                                        serde_json::to_string(&session)
                                {
                                    pending_writes.push((
                                        cand.key.clone(),
                                        cand.fingerprint.clone(),
                                        json,
                                    ));
                                }
                                if cutoff.is_none_or(|cutoff| {
                                    session.created_at >= cutoff
                                }) {
                                    hits[idx] = Some(session);
                                }
                            }
                            Err(error) => {
                                discovery.failures.push(SessionFailure {
                                    source:
                                        crate::storage::source_io::path_text(
                                            path,
                                        ),
                                    error,
                                });
                            }
                            Ok(None) => {}
                        }
                        Ok(())
                    },
                )?;
                if !pending_writes.is_empty() {
                    cache.put_batch(provider, &pending_writes);
                }
            }
            discovery.sessions = hits.into_iter().flatten().collect();
            discovery
                .sessions
                .sort_by(|a, b| b.created_at.cmp(&a.created_at));
            return Ok(discovery);
        }
    }

    crate::parallel::ordered(
        &paths,
        |path| {
            let scanned = (|| {
                if prune_mtime
                    && let Some(since) = since
                    && Timestamp::try_from(path.metadata()?.modified()?)?
                        < since
                {
                    return Ok(None);
                }
                scan(path).map(Some)
            })();
            (path, scanned)
        },
        |(path, scanned)| {
            match scanned.and_then(|scanned| {
                scanned.map_or(Ok(None), |scanned| parse(path, scanned, cutoff))
            }) {
                Ok(Some(session))
                    if cutoff
                        .is_none_or(|cutoff| session.created_at >= cutoff) =>
                {
                    discovery.sessions.push(session);
                }
                Err(error) => discovery.failures.push(SessionFailure {
                    source: crate::storage::source_io::path_text(path),
                    error,
                }),
                _ => {}
            }
            Ok(())
        },
    )?;
    discovery
        .sessions
        .sort_by(|a, b| b.created_at.cmp(&a.created_at));
    Ok(discovery)
}

pub fn find(
    base: Option<&Path>,
    files: SourceFiles,
    id: &str,
    preferred: impl Fn(&Path) -> bool,
    mut parse: impl FnMut(&Path) -> crate::Result<Option<Session>>,
) -> crate::Result<Lookup> {
    let SourceFiles { paths, failures } = files;
    let mut lookup = Lookup {
        session: None,
        failures,
    };
    if let Some(base) = base.filter(|base| base.exists()) {
        let root = base.canonicalize()?;
        for direct in [true, false] {
            for path in &paths {
                if direct && !preferred(path) {
                    continue;
                }
                let result = (|| {
                    if !path.canonicalize()?.starts_with(&root) {
                        return Ok(None);
                    }
                    parse(path)
                })();
                match result {
                    Ok(Some(session)) if session.id == id => {
                        if lookup.session.as_ref().is_none_or(|found| {
                            session.created_at > found.created_at
                        }) {
                            lookup.session = Some(session);
                        }
                        if direct {
                            return Ok(lookup);
                        }
                    }
                    Err(error) => lookup.failures.push(SessionFailure {
                        source: crate::storage::source_io::path_text(path),
                        error,
                    }),
                    _ => {}
                }
            }
        }
    }
    Ok(lookup)
}
