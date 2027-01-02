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

pub fn is_safe_path_segment(segment: &str) -> bool {
    !segment.is_empty()
        && segment != "."
        && segment != ".."
        && !segment.contains(['/', '\\', '\0'])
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

    pub fn files_filtered(
        &mut self,
        depth: Option<usize>,
        enter_dir: impl Fn(&walkdir::DirEntry) -> bool,
        accept: impl Fn(&Path, &Path) -> bool,
    ) -> crate::Result<SourceFiles> {
        self.select()?;
        let Some(base) = &self.base else {
            return Ok(SourceFiles::default());
        };
        files_filtered(base, depth, enter_dir, accept)
    }
}

pub fn files(
    base: &Path,
    depth: Option<usize>,
    accept: impl Fn(&Path, &Path) -> bool,
) -> crate::Result<SourceFiles> {
    files_filtered(base, depth, |_| true, accept)
}

pub fn files_filtered(
    base: &Path,
    depth: Option<usize>,
    enter_dir: impl Fn(&walkdir::DirEntry) -> bool,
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
    for entry in walker.into_iter().filter_entry(|entry| {
        entry.depth() == 0 || !entry.file_type().is_dir() || enter_dir(entry)
    }) {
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

fn default_prune(
    prune_mtime: bool,
    metadata: &std::fs::Metadata,
    since: Timestamp,
) -> bool {
    prune_mtime
        && metadata
            .modified()
            .ok()
            .and_then(|time| Timestamp::try_from(time).ok())
            .is_some_and(|modified| modified < since)
}

pub fn discover<S: Send>(
    provider: &'static str,
    files: SourceFiles,
    window: Window,
    prune_mtime: bool,
    scan: impl Fn(&Path) -> crate::Result<S> + Sync,
    parse: impl FnMut(&Path, S, Option<Timestamp>) -> crate::Result<Option<Session>>,
) -> crate::Result<Discovery> {
    discover_with_prune(
        provider,
        files,
        window,
        |_, metadata, since| default_prune(prune_mtime, metadata, since),
        scan,
        parse,
    )
}

pub fn discover_with_prune<S: Send>(
    provider: &'static str,
    files: SourceFiles,
    window: Window,
    should_prune: impl Fn(&Path, &std::fs::Metadata, Timestamp) -> bool + Sync,
    scan: impl Fn(&Path) -> crate::Result<S> + Sync,
    parse: impl FnMut(&Path, S, Option<Timestamp>) -> crate::Result<Option<Session>>,
) -> crate::Result<Discovery> {
    discover_impl(
        provider,
        files,
        window,
        DiscoveryCache::open_for_paths,
        should_prune,
        scan,
        parse,
    )
}

#[allow(dead_code)]
pub fn discover_uncached<S: Send>(
    files: SourceFiles,
    window: Window,
    prune_mtime: bool,
    scan: impl Fn(&Path) -> crate::Result<S> + Sync,
    parse: impl FnMut(&Path, S, Option<Timestamp>) -> crate::Result<Option<Session>>,
) -> crate::Result<Discovery> {
    discover_with_cache("", files, window, prune_mtime, None, scan, parse)
}

#[cfg_attr(not(test), allow(dead_code))]
pub fn discover_with_cache<S: Send>(
    provider: &'static str,
    files: SourceFiles,
    window: Window,
    prune_mtime: bool,
    cache: Option<DiscoveryCache>,
    scan: impl Fn(&Path) -> crate::Result<S> + Sync,
    parse: impl FnMut(&Path, S, Option<Timestamp>) -> crate::Result<Option<Session>>,
) -> crate::Result<Discovery> {
    discover_impl(
        provider,
        files,
        window,
        |_| cache,
        |_, metadata, since| default_prune(prune_mtime, metadata, since),
        scan,
        parse,
    )
}

fn stat_and_filter(
    paths: Vec<PathBuf>,
    since: Option<Timestamp>,
    should_prune: &(impl Fn(&Path, &std::fs::Metadata, Timestamp) -> bool + Sync),
) -> (Vec<PathBuf>, Vec<Option<std::fs::Metadata>>) {
    let check = |path: &Path| -> Option<Option<std::fs::Metadata>> {
        let Ok(meta) = path.metadata() else {
            return Some(None);
        };
        if let Some(since) = since
            && should_prune(path, &meta, since)
        {
            return None;
        }
        Some(Some(meta))
    };
    let mut surviving_paths = Vec::with_capacity(paths.len());
    let mut surviving_metas = Vec::with_capacity(paths.len());
    if paths.len() >= 64 {
        let _ = crate::parallel::ordered(
            &paths,
            |path| (path, check(path)),
            |(path, kept)| {
                if let Some(meta) = kept {
                    surviving_paths.push(path.clone());
                    surviving_metas.push(meta);
                }
                Ok(())
            },
        );
    } else {
        for path in paths {
            if let Some(meta) = check(&path) {
                surviving_paths.push(path);
                surviving_metas.push(meta);
            }
        }
    }
    (surviving_paths, surviving_metas)
}

fn discover_impl<S: Send>(
    provider: &'static str,
    files: SourceFiles,
    window: Window,
    open_cache: impl FnOnce(&[PathBuf]) -> Option<DiscoveryCache>,
    should_prune: impl Fn(&Path, &std::fs::Metadata, Timestamp) -> bool + Sync,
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

    // Prune stale paths before opening DiscoveryCache / checking source guards.
    let (paths, metas) = stat_and_filter(paths, since, &should_prune);
    if paths.is_empty() {
        return Ok(discovery);
    }

    let mut cache = open_cache(&paths);
    if let Some(cache) = cache.as_mut() {
        let fingerprinter = Fingerprinter::prepare(provider, &paths);
        let mut hits: Vec<Option<Session>> = vec![None; paths.len()];
        let mut misses: Vec<(usize, Option<CacheCandidate>)> = Vec::new();
        let read_ok = cache
            .with_reader(|reader| {
                let mut handle =
                    |idx: usize, candidate: Option<CacheCandidate>| {
                        if let Some(cand) = candidate {
                            if let Some(session) = reader.get(
                                provider,
                                &cand.key,
                                &cand.fingerprint,
                            ) && fingerprinter
                                .is_hit_valid(&paths[idx], &session)
                            {
                                if cutoff.is_none_or(|cutoff| {
                                    session.created_at >= cutoff
                                }) {
                                    hits[idx] = Some(session);
                                }
                            } else {
                                misses.push((idx, Some(cand)));
                            }
                        } else {
                            misses.push((idx, None));
                        }
                    };
                let fp_one = |idx: usize| -> Option<CacheCandidate> {
                    let meta = metas[idx].as_ref()?;
                    fingerprinter.fingerprint(&paths[idx], meta)
                };
                if paths.len() >= 64 {
                    let indices: Vec<usize> = (0..paths.len()).collect();
                    let _ = crate::parallel::ordered(
                        &indices,
                        |&idx| (idx, fp_one(idx)),
                        |(idx, cand)| {
                            handle(idx, cand);
                            Ok(())
                        },
                    );
                } else {
                    for idx in 0..paths.len() {
                        handle(idx, fp_one(idx));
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
                        let path = paths[miss.0].as_path();
                        (miss, scan(path))
                    },
                    |(&(idx, ref cand), scanned)| {
                        let path = paths[idx].as_path();
                        match scanned
                            .and_then(|scanned| parse(path, scanned, cutoff))
                        {
                            Ok(Some(session)) => {
                                if let Some(cand) = cand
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
        |path| (path, scan(path)),
        |(path, scanned)| {
            match scanned.and_then(|scanned| parse(path, scanned, cutoff)) {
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

enum FindProbe {
    OutsideRoot,
    Error(crate::Error),
    Candidate(CacheCandidate),
    Uncached,
}

/// Checks whether `path` lies inside `base` with no symlinks or `..` segments
/// between `base` and `path`, returning `path`'s metadata directly when safe
/// and avoiding a `realpath` syscall.
fn verified_no_symlink_metadata(
    path: &Path,
    base: &Path,
) -> Option<std::fs::Metadata> {
    let rel = path.strip_prefix(base).ok()?;
    if rel
        .components()
        .any(|c| matches!(c, std::path::Component::ParentDir))
    {
        return None;
    }
    let meta = path.symlink_metadata().ok()?;
    if meta.file_type().is_symlink() {
        return None;
    }
    let mut cur = path.parent();
    while let Some(dir) = cur {
        if dir == base {
            return Some(meta);
        }
        let dir_meta = dir.symlink_metadata().ok()?;
        if dir_meta.file_type().is_symlink() {
            return None;
        }
        cur = dir.parent();
    }
    None
}

fn record_match(lookup: &mut Lookup, session: Session, id: &str) -> bool {
    if session.id != id {
        return false;
    }
    if lookup
        .session
        .as_ref()
        .is_none_or(|found| session.created_at > found.created_at)
    {
        lookup.session = Some(session);
    }
    true
}

pub fn find_cached<S: Send>(
    provider: &'static str,
    base: Option<&Path>,
    files: SourceFiles,
    id: &str,
    preferred: impl Fn(&Path) -> bool,
    scan: impl Fn(&Path) -> crate::Result<S> + Sync,
    mut parse: impl FnMut(&Path, S) -> crate::Result<Option<Session>>,
) -> crate::Result<Lookup> {
    let SourceFiles { paths, failures } = files;
    let mut lookup = Lookup {
        session: None,
        failures,
    };
    let Some(base) = base.filter(|base| base.exists()) else {
        return Ok(lookup);
    };
    let root = base.canonicalize()?;

    let mut preferred_paths = Vec::new();
    let mut fallback = Vec::new();
    for path in paths {
        if preferred(&path) {
            preferred_paths.push(path);
        } else {
            fallback.push(path);
        }
    }

    if !preferred_paths.is_empty() {
        let mut pref_cache = DiscoveryCache::open_for_paths(&preferred_paths);
        let pref_fp = pref_cache
            .as_ref()
            .map(|_| Fingerprinter::prepare(provider, &preferred_paths));
        let mut pending_writes: Vec<(String, String, String)> = Vec::new();
        for path in &preferred_paths {
            let meta = if let Some(meta) =
                verified_no_symlink_metadata(path, base)
            {
                Some(meta)
            } else {
                match path.canonicalize() {
                    Ok(canonical) if canonical.starts_with(&root) => {
                        path.metadata().ok()
                    }
                    Ok(_) => continue,
                    Err(error) => {
                        lookup.failures.push(SessionFailure {
                            source: crate::storage::source_io::path_text(path),
                            error: error.into(),
                        });
                        continue;
                    }
                }
            };
            let candidate = meta
                .as_ref()
                .zip(pref_fp.as_ref())
                .and_then(|(m, fp)| fp.fingerprint(path, m));
            if let (Some(cache), Some(fp), Some(cand)) =
                (pref_cache.as_ref(), pref_fp.as_ref(), candidate.as_ref())
                && let Some(Some(session)) = cache.with_reader(|reader| {
                    reader.get(provider, &cand.key, &cand.fingerprint)
                })
                && fp.is_hit_valid(path, &session)
                && record_match(&mut lookup, session, id)
            {
                if !pending_writes.is_empty()
                    && let Some(cache) = pref_cache.as_mut()
                {
                    cache.put_batch(provider, &pending_writes);
                }
                return Ok(lookup);
            }
            match scan(path).and_then(|scanned| parse(path, scanned)) {
                Ok(Some(session)) => {
                    if let Some(cand) = candidate.as_ref()
                        && let Ok(json) = serde_json::to_string(&session)
                    {
                        pending_writes.push((
                            cand.key.clone(),
                            cand.fingerprint.clone(),
                            json,
                        ));
                    }
                    if record_match(&mut lookup, session, id) {
                        if !pending_writes.is_empty()
                            && let Some(cache) = pref_cache.as_mut()
                        {
                            cache.put_batch(provider, &pending_writes);
                        }
                        return Ok(lookup);
                    }
                }
                Err(error) => lookup.failures.push(SessionFailure {
                    source: crate::storage::source_io::path_text(path),
                    error,
                }),
                Ok(None) => {}
            }
        }
        if !pending_writes.is_empty()
            && let Some(cache) = pref_cache.as_mut()
        {
            cache.put_batch(provider, &pending_writes);
        }
    }

    if fallback.is_empty() {
        return Ok(lookup);
    }

    let mut cache = DiscoveryCache::open_for_paths(&fallback);
    if let Some(cache) = cache.as_mut() {
        let fingerprinter = Fingerprinter::prepare(provider, &fallback);
        let mut misses: Vec<(usize, Option<CacheCandidate>)> = Vec::new();
        let mut probe_errors: Vec<SessionFailure> = Vec::new();
        let read_ok = cache
            .with_reader(|reader| {
                let mut handle = |idx: usize, probed: FindProbe| match probed {
                    FindProbe::OutsideRoot => {}
                    FindProbe::Error(error) => {
                        probe_errors.push(SessionFailure {
                            source: crate::storage::source_io::path_text(
                                &fallback[idx],
                            ),
                            error,
                        });
                    }
                    FindProbe::Candidate(cand) => {
                        if let Some(session) =
                            reader.get(provider, &cand.key, &cand.fingerprint)
                            && fingerprinter
                                .is_hit_valid(&fallback[idx], &session)
                        {
                            record_match(&mut lookup, session, id);
                        } else {
                            misses.push((idx, Some(cand)));
                        }
                    }
                    FindProbe::Uncached => misses.push((idx, None)),
                };
                let probe_one = |path: &Path| {
                    if let Some(meta) = verified_no_symlink_metadata(path, base)
                    {
                        return fingerprinter
                            .fingerprint(path, &meta)
                            .map_or(FindProbe::Uncached, FindProbe::Candidate);
                    }
                    match path.canonicalize() {
                        Ok(canonical) if canonical.starts_with(&root) => path
                            .metadata()
                            .ok()
                            .and_then(|meta| {
                                fingerprinter.fingerprint(path, &meta)
                            })
                            .map_or(FindProbe::Uncached, FindProbe::Candidate),
                        Ok(_) => FindProbe::OutsideRoot,
                        Err(error) => FindProbe::Error(error.into()),
                    }
                };
                if fallback.len() >= 16 {
                    let indexed: Vec<(usize, &Path)> = fallback
                        .iter()
                        .enumerate()
                        .map(|(idx, path)| (idx, path.as_path()))
                        .collect();
                    let _ = crate::parallel::ordered(
                        &indexed,
                        |&(idx, path)| (idx, probe_one(path)),
                        |(idx, probed)| {
                            handle(idx, probed);
                            Ok(())
                        },
                    );
                } else {
                    for (idx, path) in fallback.iter().enumerate() {
                        handle(idx, probe_one(path));
                    }
                }
            })
            .is_some();

        if read_ok {
            lookup.failures.extend(probe_errors);
            if !misses.is_empty() {
                let mut pending_writes: Vec<(String, String, String)> =
                    Vec::new();
                crate::parallel::ordered(
                    &misses,
                    |miss| {
                        let path = fallback[miss.0].as_path();
                        (miss, scan(path))
                    },
                    |(&(idx, ref cand), scanned)| {
                        let path = fallback[idx].as_path();
                        match scanned.and_then(|s| parse(path, s)) {
                            Ok(Some(session)) => {
                                if let Some(cand) = cand
                                    && let Ok(json) =
                                        serde_json::to_string(&session)
                                {
                                    pending_writes.push((
                                        cand.key.clone(),
                                        cand.fingerprint.clone(),
                                        json,
                                    ));
                                }
                                record_match(&mut lookup, session, id);
                            }
                            Err(error) => {
                                lookup.failures.push(SessionFailure {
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
            return Ok(lookup);
        }
    }

    crate::parallel::ordered(
        &fallback,
        |path| {
            let scanned = (|| {
                if verified_no_symlink_metadata(path, base).is_none()
                    && !path.canonicalize()?.starts_with(&root)
                {
                    return Ok(None);
                }
                scan(path).map(Some)
            })();
            (path, scanned)
        },
        |(path, scanned)| {
            match scanned.and_then(|scanned| {
                scanned.map_or(Ok(None), |scanned| parse(path, scanned))
            }) {
                Ok(Some(session)) => {
                    record_match(&mut lookup, session, id);
                }
                Err(error) => lookup.failures.push(SessionFailure {
                    source: crate::storage::source_io::path_text(path),
                    error,
                }),
                Ok(None) => {}
            }
            Ok(())
        },
    )?;
    Ok(lookup)
}

#[allow(dead_code)]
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
    let Some(base) = base.filter(|base| base.exists()) else {
        return Ok(lookup);
    };
    let root = base.canonicalize()?;

    let mut fallback = Vec::new();
    for path in paths {
        if preferred(&path) {
            let result = (|| {
                if !path.canonicalize()?.starts_with(&root) {
                    return Ok(None);
                }
                parse(&path)
            })();
            match result {
                Ok(Some(session)) => {
                    if record_match(&mut lookup, session, id) {
                        return Ok(lookup);
                    }
                }
                Err(error) => lookup.failures.push(SessionFailure {
                    source: crate::storage::source_io::path_text(&path),
                    error,
                }),
                Ok(None) => {}
            }
        } else {
            fallback.push(path);
        }
    }

    if fallback.len() >= 16 {
        crate::parallel::ordered(
            &fallback,
            |path| (path, path.canonicalize()),
            |(path, canonical)| {
                let result = match canonical {
                    Ok(canonical) if canonical.starts_with(&root) => {
                        parse(path)
                    }
                    Ok(_) => Ok(None),
                    Err(error) => Err(error.into()),
                };
                match result {
                    Ok(Some(session)) => {
                        record_match(&mut lookup, session, id);
                    }
                    Err(error) => lookup.failures.push(SessionFailure {
                        source: crate::storage::source_io::path_text(path),
                        error,
                    }),
                    Ok(None) => {}
                }
                Ok(())
            },
        )?;
    } else {
        for path in &fallback {
            let result = (|| {
                if !path.canonicalize()?.starts_with(&root) {
                    return Ok(None);
                }
                parse(path)
            })();
            match result {
                Ok(Some(session)) => {
                    record_match(&mut lookup, session, id);
                }
                Err(error) => lookup.failures.push(SessionFailure {
                    source: crate::storage::source_io::path_text(path),
                    error,
                }),
                Ok(None) => {}
            }
        }
    }
    Ok(lookup)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    #[test]
    fn find_cached_fallback_scans_parallel_and_respects_root_boundary() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("sessions");
        let outside = dir.path().join("outside");
        std::fs::create_dir_all(&root).unwrap();
        std::fs::create_dir_all(&outside).unwrap();

        let mut paths = Vec::new();
        for i in 0..24usize {
            let path = root.join(format!("file-{i}.jsonl"));
            std::fs::write(&path, format!("{i}")).unwrap();
            paths.push(path);
        }
        let target_id = "non-filename-id";
        let target_path = root.join("file-17.jsonl");
        std::fs::write(&target_path, target_id).unwrap();

        #[cfg(unix)]
        {
            let external = outside.join("escaped.jsonl");
            std::fs::write(&external, target_id).unwrap();
            let link = root.join("escape-link.jsonl");
            std::os::unix::fs::symlink(&external, &link).unwrap();
            paths.push(link);
        }

        let scans = AtomicUsize::new(0);
        let created_base = "2026-01-15T12:00:00Z".parse::<Timestamp>().unwrap();
        let lookup = find_cached(
            "claude",
            Some(&root),
            SourceFiles {
                paths: paths.clone(),
                failures: Vec::new(),
            },
            target_id,
            |_| false,
            |path| {
                scans.fetch_add(1, Ordering::Relaxed);
                let body = std::fs::read_to_string(path)?;
                Ok(body)
            },
            |path, body| {
                Ok(Some(Session::new(
                    body,
                    "Title".into(),
                    path.to_owned(),
                    created_base,
                    created_base,
                )))
            },
        )
        .unwrap();
        let found = lookup.session.expect("fallback should find target");
        assert_eq!(found.id, target_id);
        assert_eq!(found.source_path, target_path);
        assert_eq!(scans.load(Ordering::Relaxed), 24);

        // Missing ID returns None cleanly.
        let miss = find_cached(
            "claude",
            Some(&root),
            SourceFiles {
                paths,
                failures: Vec::new(),
            },
            "does-not-exist",
            |_| false,
            |path| std::fs::read_to_string(path).map_err(Into::into),
            |path, body| {
                Ok(Some(Session::new(
                    body,
                    "Title".into(),
                    path.to_owned(),
                    created_base,
                    created_base,
                )))
            },
        )
        .unwrap();
        assert!(miss.session.is_none());
    }
}
