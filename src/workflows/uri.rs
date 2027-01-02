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
use agent_dump_core::query::transcript;
use agent_dump_core::session::cache as session_cache;
use agent_dump_core::session::{Message, Part, Session, SessionData};
use agent_dump_core::storage::private_files;
use agent_dump_core::storage::source_io::path_text;
use serde::Serialize;
#[cfg(unix)]
use std::collections::HashSet;
use std::collections::VecDeque;
use std::fs::{File, OpenOptions};
use std::io::{BufReader, BufWriter, Read, Seek, SeekFrom, Write};
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::SystemTime;

const HEAD_CACHE_LIMIT: usize = 512;
const NEGATIVE_HEAD_CACHE_LIMIT: usize = 128;
const MAX_TREE_ENTRIES: usize = 250_000;
const MAX_TREE_DEPTH: usize = 32;
const PARALLEL_STAT_THRESHOLD: usize = 256;
const HOT_DIR_WINDOW_NANOS: i128 = 2_000_000_000;

const DISK_CACHE_MAGIC_READ: &[u8; 8] = b"ADRC0002";
const DISK_CACHE_MAGIC_DETAILS: &[u8; 8] = b"ADRD0002";
const DISK_CACHE_MAGIC_CTX: &[u8; 8] = b"ADCC0002";
const DISK_CACHE_SUFFIX_READ: &str = "read2";
const DISK_CACHE_SUFFIX_DETAILS: &str = "details2";
const DISK_CACHE_SUFFIX_CTX: &str = "ctx2";
const DISK_CACHE_MAX_BYTES: u64 = 192 << 20;
const DISK_CACHE_MAX_ENTRIES: usize = 8;
const DISK_CACHE_MIN_PERSIST_BYTES: usize = 64 * 1024;
const READ_INDEX_ENTRY_BYTES: usize = 32;
const DETAILS_INDEX_ENTRY_BYTES: usize = 24;
const CTX_INDEX_ENTRY_BYTES: usize = 12;
const DISK_SLIDING_BLOCK_BYTES: usize = 256 * 1024;
const DISK_SLIDING_MAX_RECORD_BYTES: usize = 64 * 1024;

const HEADER_FLAG_INCOMPLETE: u8 = 1;
const HEADER_FLAG_ZH: u8 = 2;
const HEADER_FLAG_NO_EXTRA_DETAILS: u8 = 4;

const READ_MSG_HAS_DATED: u8 = 1;
const READ_MSG_HAS_UNSAFE: u8 = 2;
const READ_MSG_NON_EMPTY: u8 = 4;
const READ_MSG_INDEXED_SEGMENTS: u8 = 8;

const DETAILS_MSG_ALL_SAFE_ASCII: u8 = 1;
const DETAILS_MSG_HAS_CHECKPOINTS: u8 = 2;

const SEG_FLAG_ALL_SAFE_ASCII: u8 = 1;
const SEG_FLAG_HAS_UNSAFE: u8 = 2;

const STANDARD_ROLES: [&str; 9] = [
    "user",
    "assistant",
    "developer",
    "system",
    "tool",
    "branch_summary",
    "compaction",
    "custom",
    "unknown",
];

pub enum ReadOperation {
    Prompt,
    Page(query_read::Request),
}

#[allow(
    clippy::struct_excessive_bools,
    reason = "Independent CLI flags passed to URI workflow"
)]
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
    pub open: bool,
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

fn sources_valid(sources: &[SourceStat]) -> bool {
    !sources.is_empty()
        && sources
            .iter()
            .all(|source| session_cache::stat_path(&source.path) == source.stat)
}

fn system_time_to_nanos(time: SystemTime) -> i128 {
    match time.duration_since(SystemTime::UNIX_EPOCH) {
        Ok(duration) => {
            i128::try_from(duration.as_nanos()).unwrap_or(i128::MAX)
        }
        Err(error) => {
            -i128::try_from(error.duration().as_nanos()).unwrap_or(i128::MAX)
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct EntryStat {
    modified: Option<i128>,
    changed: Option<i128>,
    size: Option<u64>,
    #[cfg(unix)]
    ino: Option<u64>,
}

impl EntryStat {
    const MISSING: Self = Self {
        modified: None,
        changed: None,
        size: None,
        #[cfg(unix)]
        ino: None,
    };

    fn from_meta(meta: &std::fs::Metadata) -> Self {
        let (modified, changed, size) = metadata_stat(meta);
        #[cfg(unix)]
        let ino = {
            use std::os::unix::fs::MetadataExt;
            Some(meta.ino())
        };
        Self {
            modified,
            changed,
            size: Some(size),
            #[cfg(unix)]
            ino,
        }
    }

    #[cfg(unix)]
    fn from_file_stat(st: &nix::sys::stat::FileStat) -> Self {
        Self {
            modified: Some(
                i128::from(st.st_mtime) * 1_000_000_000
                    + i128::from(st.st_mtime_nsec),
            ),
            changed: Some(
                i128::from(st.st_ctime) * 1_000_000_000
                    + i128::from(st.st_ctime_nsec),
            ),
            size: u64::try_from(st.st_size).ok(),
            #[allow(
                clippy::unnecessary_cast,
                reason = "st_ino width varies across Unix targets"
            )]
            ino: Some(st.st_ino as u64),
        }
    }

    fn from_path(path: &Path) -> Self {
        std::fs::metadata(path)
            .ok()
            .as_ref()
            .map_or(Self::MISSING, Self::from_meta)
    }
}

struct WatchedDir {
    path: PathBuf,
    stat: EntryStat,
    children_hash: u64,
    children_count: usize,
    // Coarse-tick filesystems may keep a just-modified directory's mtime
    // unchanged across rapid edits, so recently touched dirs re-check names.
    hot: bool,
    files: Vec<(std::ffi::OsString, EntryStat)>,
}

struct WatchedFile {
    path: PathBuf,
    stat: EntryStat,
}

pub struct ProviderTreeSnapshot {
    watched_roots: Vec<PathBuf>,
    watched_file_roots: Vec<PathBuf>,
    search_roots: Vec<(PathBuf, bool)>,
    dirs: Vec<WatchedDir>,
    root_files: Vec<WatchedFile>,
    total_files: usize,
    skip_tool_results: bool,
    pub fingerprint: String,
}

impl ProviderTreeSnapshot {
    fn search_roots_unchanged(&self) -> bool {
        self.search_roots
            .iter()
            .all(|(root, existed)| root.exists() == *existed)
    }

    pub fn watched_file_roots(&self) -> &[PathBuf] {
        &self.watched_file_roots
    }

    pub fn paths_unchanged(&self, paths: &[PathBuf]) -> bool {
        if paths.is_empty() || !self.search_roots_unchanged() {
            return false;
        }
        paths.iter().all(|path| self.single_path_unchanged(path))
    }

    fn single_path_unchanged(&self, path: &Path) -> bool {
        if let Ok(idx) = self
            .root_files
            .binary_search_by(|file| file.path.as_path().cmp(path))
        {
            return file_unchanged(&self.root_files[idx]);
        }
        if let (Some(parent), Some(name)) = (path.parent(), path.file_name())
            && let Ok(dir_idx) = self
                .dirs
                .binary_search_by(|dir| dir.path.as_path().cmp(parent))
            && let Ok(file_idx) = self.dirs[dir_idx]
                .files
                .binary_search_by(|(n, _)| n.as_os_str().cmp(name))
        {
            let expected = self.dirs[dir_idx].files[file_idx].1;
            return file_path_unchanged(path, expected);
        }
        if let Ok(idx) = self
            .dirs
            .binary_search_by(|dir| dir.path.as_path().cmp(path))
        {
            return dir_header_unchanged(
                &self.dirs[idx],
                self.skip_tool_results,
            );
        }
        let under_watched =
            self.watched_roots.iter().any(|root| path.starts_with(root));
        let skipped = self.skip_tool_results
            && path.components().any(|c| c.as_os_str() == "tool-results");
        under_watched
            && !skipped
            && EntryStat::from_path(path) == EntryStat::MISSING
    }

    pub fn is_unchanged(&self) -> bool {
        if !self.search_roots_unchanged() {
            return false;
        }
        if !self.root_files.iter().all(file_unchanged) {
            return false;
        }
        if self.dirs.is_empty() {
            return true;
        }
        if self.dirs.len() + self.total_files <= PARALLEL_STAT_THRESHOLD
            || self.dirs.len() <= 1
        {
            return self.dirs.iter().all(|dir| {
                dir_and_files_unchanged(dir, self.skip_tool_results)
            });
        }
        let workers = std::thread::available_parallelism()
            .map_or(4, std::num::NonZero::get);
        // macOS APFS serializes stat storms across many threads; cap worker
        // fanout so kernel vnode locks do not thrash.
        #[cfg(target_os = "macos")]
        let dir_workers = workers.min(4).min(self.dirs.len());
        #[cfg(not(target_os = "macos"))]
        let dir_workers = workers.min(self.dirs.len());
        if dir_workers <= 1 {
            return self.dirs.iter().all(|dir| {
                dir_and_files_unchanged(dir, self.skip_tool_results)
            });
        }
        let next_idx = AtomicUsize::new(0);
        let changed = AtomicBool::new(false);
        let skip_tool_results = self.skip_tool_results;
        std::thread::scope(|scope| {
            for _ in 0..dir_workers {
                let dirs = &self.dirs;
                let next_idx = &next_idx;
                let changed = &changed;
                scope.spawn(move || {
                    loop {
                        if changed.load(Ordering::Relaxed) {
                            return;
                        }
                        let idx = next_idx.fetch_add(1, Ordering::Relaxed);
                        let Some(dir) = dirs.get(idx) else {
                            return;
                        };
                        if !dir_and_files_unchanged(dir, skip_tool_results) {
                            changed.store(true, Ordering::Relaxed);
                            return;
                        }
                    }
                });
            }
        });
        !changed.load(Ordering::Relaxed)
    }
}

pub fn snapshot_provider_tree(
    scheme: &str,
    provider: &mut dyn Provider,
) -> Option<ProviderTreeSnapshot> {
    let search_roots: Vec<PathBuf> = provider
        .search_roots()
        .ok()?
        .into_iter()
        .map(|(_, path)| path)
        .collect();
    // Single-file SQLite providers report their parent directory as
    // `protected_roots`; watch only the active DB file (+ -wal/-shm) so
    // sibling directories are not walked redundantly.
    let single_db =
        matches!(scheme, "opencode" | "zcode" | "cherry" | "minimax")
            .then(|| search_roots.iter().find(|path| path.is_file()).cloned())
            .flatten();
    let watched_roots = if let Some(db) = single_db {
        vec![db]
    } else {
        let protected = provider.protected_roots().ok()?;
        let mut roots = Vec::with_capacity(protected.len() + 2);
        for root in protected {
            let root = if scheme == "claude"
                && root.file_name().is_none_or(|name| name != "projects")
                && root.join("projects").is_dir()
            {
                root.join("projects")
            } else {
                root
            };
            if !roots.contains(&root) {
                roots.push(root.clone());
            }
            if scheme == "codex"
                && let Some(parent) = root.parent()
            {
                for sibling in ["archived_sessions", "session_index.jsonl"] {
                    let candidate = parent.join(sibling);
                    if !roots.contains(&candidate) {
                        roots.push(candidate);
                    }
                }
            }
        }
        roots
    };
    let skip_tool_results = matches!(scheme, "claude" | "qoder" | "qoder-cn");
    build_tree_snapshot(watched_roots, search_roots, skip_tool_results)
}

fn should_skip_entry(skip_tool_results: bool, name: &std::ffi::OsStr) -> bool {
    skip_tool_results && name == "tool-results"
}

const fn is_hot_dir(stat: EntryStat, snapshot_now_nanos: i128) -> bool {
    let modified_recent = match stat.modified {
        Some(ts) => {
            snapshot_now_nanos.saturating_sub(ts).abs() <= HOT_DIR_WINDOW_NANOS
        }
        None => true,
    };
    let changed_recent = match stat.changed {
        Some(ts) => {
            snapshot_now_nanos.saturating_sub(ts).abs() <= HOT_DIR_WINDOW_NANOS
        }
        None => true,
    };
    modified_recent || changed_recent
}

fn dir_children_unchanged(dir: &WatchedDir, skip_tool_results: bool) -> bool {
    let Ok(read_dir) = std::fs::read_dir(&dir.path) else {
        return false;
    };
    let mut hash = 0u64;
    let mut count = 0usize;
    for item in read_dir {
        let Ok(item) = item else {
            return false;
        };
        let name = item.file_name();
        if should_skip_entry(skip_tool_results, &name) {
            continue;
        }
        let h = hash_bytes_64(0x517c_c1b7_2722_0a95, name.as_encoded_bytes());
        hash = hash.wrapping_add(h ^ mix64(h));
        count += 1;
    }
    count == dir.children_count && hash == dir.children_hash
}

fn dir_header_unchanged(dir: &WatchedDir, skip_tool_results: bool) -> bool {
    let Ok(meta) = std::fs::metadata(&dir.path) else {
        return false;
    };
    if !meta.is_dir() || EntryStat::from_meta(&meta) != dir.stat {
        return false;
    }
    !dir.hot || dir_children_unchanged(dir, skip_tool_results)
}

#[cfg(unix)]
fn dir_and_files_unchanged(dir: &WatchedDir, skip_tool_results: bool) -> bool {
    use nix::fcntl::AtFlags;
    use nix::sys::stat::{SFlag, fstatat};

    let Ok(dir_file) = File::open(&dir.path) else {
        return false;
    };
    let Ok(meta) = dir_file.metadata() else {
        return false;
    };
    if !meta.is_dir() || EntryStat::from_meta(&meta) != dir.stat {
        return false;
    }
    if dir.hot && !dir_children_unchanged(dir, skip_tool_results) {
        return false;
    }
    let fmt_mask = SFlag::S_IFMT.bits();
    let dir_bits = SFlag::S_IFDIR.bits();
    for (name, expected) in &dir.files {
        match fstatat(&dir_file, name.as_os_str(), AtFlags::empty()) {
            Ok(st) => {
                let is_dir = (st.st_mode & fmt_mask) == dir_bits;
                if is_dir || EntryStat::from_file_stat(&st) != *expected {
                    return false;
                }
            }
            Err(_) => {
                if *expected != EntryStat::MISSING {
                    return false;
                }
            }
        }
    }
    true
}

#[cfg(not(unix))]
fn dir_and_files_unchanged(dir: &WatchedDir, skip_tool_results: bool) -> bool {
    if !dir_header_unchanged(dir, skip_tool_results) {
        return false;
    }
    let mut buf = dir.path.clone();
    for (name, expected) in &dir.files {
        buf.push(name);
        let ok = file_path_unchanged(&buf, *expected);
        buf.pop();
        if !ok {
            return false;
        }
    }
    true
}

fn file_path_unchanged(path: &Path, expected: EntryStat) -> bool {
    match std::fs::metadata(path) {
        Ok(meta) => !meta.is_dir() && EntryStat::from_meta(&meta) == expected,
        Err(_) => expected == EntryStat::MISSING,
    }
}

fn file_unchanged(file: &WatchedFile) -> bool {
    file_path_unchanged(&file.path, file.stat)
}

#[inline]
const fn mix64(mut x: u64) -> u64 {
    x ^= x >> 30;
    x = x.wrapping_mul(0xbf58_476d_1ce4_e5b9);
    x ^= x >> 27;
    x = x.wrapping_mul(0x94d0_49bb_1331_11eb);
    x ^ (x >> 31)
}

#[inline]
fn hash_bytes_64(seed: u64, bytes: &[u8]) -> u64 {
    let mut h = seed ^ (bytes.len() as u64).wrapping_mul(0x9e37_79b9_7f4a_7c15);
    let mut chunks = bytes.chunks_exact(8);
    for chunk in &mut chunks {
        let word = u64::from_le_bytes(chunk.try_into().unwrap());
        h = mix64(h ^ word);
    }
    let rem = chunks.remainder();
    if !rem.is_empty() {
        let mut tail = [0u8; 8];
        tail[..rem.len()].copy_from_slice(rem);
        h = mix64(h ^ u64::from_le_bytes(tail));
    }
    h
}

#[inline]
fn metadata_stat(
    meta: &std::fs::Metadata,
) -> (Option<i128>, Option<i128>, u64) {
    #[cfg(unix)]
    let (modified, changed) = {
        use std::os::unix::fs::MetadataExt;
        (
            Some(
                i128::from(meta.mtime()) * 1_000_000_000
                    + i128::from(meta.mtime_nsec()),
            ),
            Some(
                i128::from(meta.ctime()) * 1_000_000_000
                    + i128::from(meta.ctime_nsec()),
            ),
        )
    };
    #[cfg(not(unix))]
    let (modified, changed) = (
        meta.modified().ok().map(system_time_to_nanos),
        meta.created().ok().map(system_time_to_nanos),
    );
    (modified, changed, meta.len())
}

#[cfg(unix)]
fn dir_identity(meta: &std::fs::Metadata) -> (u64, u64) {
    use std::os::unix::fs::MetadataExt;
    (meta.dev(), meta.ino())
}

#[inline]
fn mix_i128(h1: &mut u64, h2: &mut u64, value: i128, salt1: u64, salt2: u64) {
    let bytes = value.to_le_bytes();
    let lo = u64::from_le_bytes(bytes[0..8].try_into().unwrap());
    let hi = u64::from_le_bytes(bytes[8..16].try_into().unwrap());
    *h1 = mix64(*h1 ^ lo ^ salt1);
    *h2 = mix64(*h2 ^ hi ^ salt2);
}

#[inline]
fn mix_entry(
    acc: &mut [u64; 3],
    parent_hash: u64,
    name_bytes: &[u8],
    stat: EntryStat,
) {
    let mut h1 = hash_bytes_64(parent_hash ^ 0x517c_c1b7_2722_0a95, name_bytes);
    let mut h2 = hash_bytes_64(parent_hash ^ 0x94d0_49bb_1331_11eb, name_bytes);
    if let Some(m) = stat.modified {
        mix_i128(&mut h1, &mut h2, m, 1, 3);
    }
    if let Some(c) = stat.changed {
        mix_i128(&mut h1, &mut h2, c, 5, 7);
    }
    if let Some(size) = stat.size {
        h1 = mix64(h1 ^ size ^ 11);
        h2 = mix64(h2 ^ size.rotate_left(17) ^ 13);
    }
    acc[0] = acc[0].wrapping_add(h1);
    acc[1] ^= h2;
    acc[2] = acc[2].wrapping_add(mix64(h1 ^ h2));
}

struct DirTask {
    path: PathBuf,
    dir_hash: u64,
    depth: usize,
    stat: EntryStat,
}

struct WalkAccum {
    acc: [u64; 3],
    dirs: Vec<WatchedDir>,
    root_files: Vec<WatchedFile>,
    total_files: usize,
    entries: usize,
}

impl WalkAccum {
    const fn new() -> Self {
        Self {
            acc: [0; 3],
            dirs: Vec::new(),
            root_files: Vec::new(),
            total_files: 0,
            entries: 0,
        }
    }
}

#[allow(
    clippy::too_many_arguments,
    reason = "Directory scan shares walk accumulators and cycle/limit guards"
)]
fn scan_directory(
    task: DirTask,
    skip_tool_results: bool,
    snapshot_now_nanos: i128,
    entry_budget: &AtomicUsize,
    aborted: &AtomicBool,
    #[cfg(unix)] seen_symlink_dirs: &Mutex<HashSet<(u64, u64)>>,
    accum: &mut WalkAccum,
    out_children: &mut impl Extend<DirTask>,
) -> bool {
    if aborted.load(Ordering::Relaxed) || task.depth >= MAX_TREE_DEPTH {
        aborted.store(true, Ordering::Relaxed);
        return false;
    }
    let Ok(read_dir) = std::fs::read_dir(&task.path) else {
        aborted.store(true, Ordering::Relaxed);
        return false;
    };
    let mut children_hash = 0u64;
    let mut children_count = 0usize;
    let mut local_added = 0usize;
    let mut dir_files: Vec<(std::ffi::OsString, EntryStat)> = Vec::new();
    for item in read_dir {
        let Ok(item) = item else {
            aborted.store(true, Ordering::Relaxed);
            return false;
        };
        let name = item.file_name();
        if should_skip_entry(skip_tool_results, &name) {
            continue;
        }
        let name_bytes = name.as_encoded_bytes();
        let nh = hash_bytes_64(0x517c_c1b7_2722_0a95, name_bytes);
        children_hash = children_hash.wrapping_add(nh ^ mix64(nh));
        children_count += 1;

        let Ok(file_type) = item.file_type() else {
            aborted.store(true, Ordering::Relaxed);
            return false;
        };
        let is_symlink = file_type.is_symlink();
        #[cfg(unix)]
        let meta = if is_symlink {
            std::fs::metadata(item.path()).ok()
        } else {
            item.metadata().ok()
        };
        // On Windows, DirEntry::metadata() reads the parent directory's NTFS
        // index cache ($FILE_NAME), whose timestamps lag behind the entry's
        // authoritative MFT record returned by std::fs::metadata().
        #[cfg(not(unix))]
        let meta = std::fs::metadata(item.path()).ok();
        let is_dir = file_type.is_dir()
            || (is_symlink
                && meta.as_ref().is_some_and(std::fs::Metadata::is_dir));
        let stat = meta
            .as_ref()
            .map_or(EntryStat::MISSING, EntryStat::from_meta);
        mix_entry(&mut accum.acc, task.dir_hash, name_bytes, stat);
        local_added += 1;

        if is_dir {
            let path = item.path();
            let recurse = if is_symlink {
                #[cfg(unix)]
                {
                    meta.as_ref().is_some_and(|m| {
                        seen_symlink_dirs
                            .lock()
                            .unwrap()
                            .insert(dir_identity(m))
                    })
                }
                #[cfg(not(unix))]
                {
                    task.depth + 1 < MAX_TREE_DEPTH
                }
            } else {
                true
            };
            if recurse {
                let child_hash = hash_bytes_64(task.dir_hash, name_bytes);
                out_children.extend(std::iter::once(DirTask {
                    path,
                    dir_hash: child_hash,
                    depth: task.depth + 1,
                    stat,
                }));
            } else {
                accum.dirs.push(WatchedDir {
                    path,
                    stat,
                    children_hash: 0,
                    children_count: 0,
                    hot: false,
                    files: Vec::new(),
                });
            }
        } else {
            dir_files.push((name, stat));
        }
    }
    accum.entries += local_added;
    accum.total_files += dir_files.len();
    if entry_budget.fetch_add(local_added, Ordering::Relaxed) + local_added
        > MAX_TREE_ENTRIES
    {
        aborted.store(true, Ordering::Relaxed);
        return false;
    }
    dir_files.sort_unstable_by(|a, b| a.0.cmp(&b.0));
    accum.dirs.push(WatchedDir {
        path: task.path,
        stat: task.stat,
        children_hash,
        children_count,
        hot: is_hot_dir(task.stat, snapshot_now_nanos),
        files: dir_files,
    });
    true
}

fn build_tree_snapshot(
    watched_roots: Vec<PathBuf>,
    search_roots: Vec<PathBuf>,
    skip_tool_results: bool,
) -> Option<ProviderTreeSnapshot> {
    let snapshot_now_nanos = system_time_to_nanos(SystemTime::now());
    let mut accum = WalkAccum::new();
    let mut search_root_states = Vec::with_capacity(search_roots.len());
    let mut watched_file_roots = Vec::new();
    let mut pending_dirs = VecDeque::new();
    #[cfg(unix)]
    let seen_symlink_dirs: Mutex<HashSet<(u64, u64)>> =
        Mutex::new(HashSet::new());

    for (idx, root) in search_roots.into_iter().enumerate() {
        let existed = root.exists();
        let bytes = root.as_os_str().as_encoded_bytes();
        let h = hash_bytes_64(
            (idx as u64).wrapping_mul(0x9e37_79b9_7f4a_7c15)
                ^ u64::from(existed),
            bytes,
        );
        accum.acc[0] = accum.acc[0].wrapping_add(h);
        accum.acc[1] ^= mix64(h);
        search_root_states.push((root, existed));
    }

    for (root_idx, root) in watched_roots.iter().enumerate() {
        let root_seed = hash_bytes_64(
            (root_idx as u64) ^ 0xa076_1d64_78bd_642f,
            root.as_os_str().as_encoded_bytes(),
        );
        let Ok(root_meta) = std::fs::metadata(root) else {
            mix_entry(&mut accum.acc, root_seed, b"", EntryStat::MISSING);
            accum.root_files.push(WatchedFile {
                path: root.clone(),
                stat: EntryStat::MISSING,
            });
            watched_file_roots.push(root.clone());
            accum.entries += 1;
            continue;
        };
        let stat = EntryStat::from_meta(&root_meta);
        mix_entry(&mut accum.acc, root_seed, b"", stat);
        accum.entries += 1;
        if root_meta.is_file() {
            accum.root_files.push(WatchedFile {
                path: root.clone(),
                stat,
            });
            watched_file_roots.push(root.clone());
            for suffix in ["-wal", "-shm"] {
                let mut sidecar = root.as_os_str().to_owned();
                sidecar.push(suffix);
                let sidecar_path = PathBuf::from(sidecar);
                let sidecar_stat = EntryStat::from_path(&sidecar_path);
                mix_entry(
                    &mut accum.acc,
                    root_seed,
                    suffix.as_bytes(),
                    sidecar_stat,
                );
                accum.root_files.push(WatchedFile {
                    path: sidecar_path.clone(),
                    stat: sidecar_stat,
                });
                watched_file_roots.push(sidecar_path);
                accum.entries += 1;
            }
            continue;
        }
        if !root_meta.is_dir() {
            accum.root_files.push(WatchedFile {
                path: root.clone(),
                stat,
            });
            continue;
        }
        #[cfg(unix)]
        {
            seen_symlink_dirs
                .lock()
                .unwrap()
                .insert(dir_identity(&root_meta));
        }
        pending_dirs.push_back(DirTask {
            path: root.clone(),
            dir_hash: root_seed,
            depth: 0,
            stat,
        });
    }

    let entry_budget = AtomicUsize::new(accum.entries);
    let aborted = AtomicBool::new(false);
    let workers =
        std::thread::available_parallelism().map_or(4, std::num::NonZero::get);
    let fanout_target = workers.saturating_mul(2).max(4);

    while !pending_dirs.is_empty() && pending_dirs.len() < fanout_target {
        let task = pending_dirs.pop_front().unwrap();
        if !scan_directory(
            task,
            skip_tool_results,
            snapshot_now_nanos,
            &entry_budget,
            &aborted,
            #[cfg(unix)]
            &seen_symlink_dirs,
            &mut accum,
            &mut pending_dirs,
        ) {
            return None;
        }
    }

    if !pending_dirs.is_empty() {
        let tasks: Vec<DirTask> = pending_dirs.into_iter().collect();
        let next_idx = AtomicUsize::new(0);
        #[cfg(target_os = "macos")]
        let active_workers = workers.min(4).min(tasks.len()).max(1);
        #[cfg(not(target_os = "macos"))]
        let active_workers = workers.min(tasks.len()).max(1);
        let results: Mutex<Vec<WalkAccum>> =
            Mutex::new(Vec::with_capacity(active_workers));
        std::thread::scope(|scope| {
            for _ in 0..active_workers {
                let tasks = &tasks;
                let next_idx = &next_idx;
                let entry_budget = &entry_budget;
                let aborted = &aborted;
                #[cfg(unix)]
                let seen_symlink_dirs = &seen_symlink_dirs;
                let results = &results;
                scope.spawn(move || {
                    let mut local = WalkAccum::new();
                    let mut stack = Vec::new();
                    loop {
                        if aborted.load(Ordering::Relaxed) {
                            return;
                        }
                        let idx = next_idx.fetch_add(1, Ordering::Relaxed);
                        let Some(root_task) = tasks.get(idx) else {
                            break;
                        };
                        stack.push(DirTask {
                            path: root_task.path.clone(),
                            dir_hash: root_task.dir_hash,
                            depth: root_task.depth,
                            stat: root_task.stat,
                        });
                        while let Some(task) = stack.pop() {
                            if !scan_directory(
                                task,
                                skip_tool_results,
                                snapshot_now_nanos,
                                entry_budget,
                                aborted,
                                #[cfg(unix)]
                                seen_symlink_dirs,
                                &mut local,
                                &mut stack,
                            ) {
                                return;
                            }
                        }
                    }
                    results.lock().unwrap().push(local);
                });
            }
        });
        if aborted.load(Ordering::Relaxed) {
            return None;
        }
        for local in results.into_inner().unwrap() {
            accum.acc[0] = accum.acc[0].wrapping_add(local.acc[0]);
            accum.acc[1] ^= local.acc[1];
            accum.acc[2] = accum.acc[2].wrapping_add(local.acc[2]);
            accum.entries += local.entries;
            accum.total_files += local.total_files;
            accum.dirs.extend(local.dirs);
            accum.root_files.extend(local.root_files);
        }
    }

    if aborted.load(Ordering::Relaxed) || accum.entries > MAX_TREE_ENTRIES {
        return None;
    }
    accum.dirs.sort_unstable_by(|a, b| a.path.cmp(&b.path));
    accum.dirs.dedup_by(|a, b| a.path == b.path);
    accum
        .root_files
        .sort_unstable_by(|a, b| a.path.cmp(&b.path));
    accum.root_files.dedup_by(|a, b| a.path == b.path);
    let fingerprint = format!(
        "{:016x}{:016x}{:016x}{:016x}",
        accum.acc[0], accum.acc[1], accum.acc[2], accum.entries as u64
    );
    Some(ProviderTreeSnapshot {
        watched_roots,
        watched_file_roots,
        search_roots: search_root_states,
        dirs: accum.dirs,
        root_files: accum.root_files,
        total_files: accum.total_files,
        skip_tool_results,
        fingerprint,
    })
}

struct CachedSession {
    sources: Vec<SourceStat>,
    data: Arc<SessionData>,
    revision: String,
    bytes: usize,
    incomplete: bool,
    warnings: Vec<u8>,
    zh: bool,
    read_cache: Mutex<query_read::ReadCache>,
}

struct CacheInsert {
    sources: Vec<SourceStat>,
    data: Arc<SessionData>,
    revision: String,
    bytes: usize,
    incomplete: bool,
    warnings: Vec<u8>,
    zh: bool,
}

#[derive(Clone)]
struct CachedHead {
    sources: Vec<SourceStat>,
    session: Session,
    incomplete: bool,
    warnings: Vec<u8>,
    zh: bool,
}

pub struct SessionCache {
    entries: VecDeque<((String, String), Arc<CachedSession>)>,
    heads: VecDeque<((String, String), CachedHead)>,
    misses: VecDeque<((String, String), ProviderTreeSnapshot)>,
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
            heads: VecDeque::new(),
            misses: VecDeque::new(),
            entry_limit,
            byte_limit,
        }
    }

    fn get(
        &mut self,
        scheme: &str,
        id: &str,
        zh: bool,
    ) -> Option<Arc<CachedSession>> {
        let position = self
            .entries
            .iter()
            .position(|((s, i), _)| s == scheme && i == id)?;
        let (key, entry) = self.entries.remove(position)?;
        let valid = sources_valid(&entry.sources)
            && (entry.warnings.is_empty() || entry.zh == zh);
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

    fn evict_head(&mut self, scheme: &str, id: &str) {
        if let Some(position) = self
            .heads
            .iter()
            .position(|((s, i), _)| s == scheme && i == id)
        {
            self.heads.remove(position);
        }
    }

    fn evict_miss(&mut self, scheme: &str, id: &str) {
        if let Some(position) = self
            .misses
            .iter()
            .position(|((s, i), _)| s == scheme && i == id)
        {
            self.misses.remove(position);
        }
    }

    fn total_bytes(&self) -> usize {
        self.entries.iter().map(|(_, entry)| entry.bytes).sum()
    }

    fn insert(
        &mut self,
        scheme: &str,
        id: &str,
        entry: CacheInsert,
    ) -> Option<Arc<CachedSession>> {
        self.evict(scheme, id);
        self.evict_miss(scheme, id);
        if self.entry_limit == 0
            || self.byte_limit == 0
            || entry.sources.is_empty()
        {
            return None;
        }
        let bytes = entry.bytes.saturating_add(entry.warnings.len());
        let cached = Arc::new(CachedSession {
            sources: entry.sources,
            data: entry.data,
            revision: entry.revision,
            bytes,
            incomplete: entry.incomplete,
            warnings: entry.warnings,
            zh: entry.zh,
            read_cache: Mutex::new(query_read::ReadCache::default()),
        });
        if bytes > self.byte_limit {
            // Retain at most one active oversized session so multi-page reads
            // avoid thrashing disk while memory remains strictly bounded.
            self.entries.clear();
            self.entries.push_back((
                (scheme.to_owned(), id.to_owned()),
                Arc::clone(&cached),
            ));
            return Some(cached);
        }
        self.entries.push_back((
            (scheme.to_owned(), id.to_owned()),
            Arc::clone(&cached),
        ));
        while self.entries.len() > self.entry_limit
            || (self.entries.len() > 1 && self.total_bytes() > self.byte_limit)
        {
            self.entries.pop_front();
        }
        Some(cached)
    }

    fn get_head(
        &mut self,
        scheme: &str,
        id: &str,
        zh: bool,
    ) -> Option<CachedHead> {
        let position = self
            .heads
            .iter()
            .position(|((s, i), _)| s == scheme && i == id)?;
        let (key, entry) = self.heads.remove(position)?;
        let valid = sources_valid(&entry.sources)
            && (entry.warnings.is_empty() || entry.zh == zh);
        if valid {
            self.heads.push_back((key, entry.clone()));
            Some(entry)
        } else {
            self.evict(scheme, id);
            None
        }
    }

    fn insert_head(&mut self, scheme: &str, id: &str, entry: CachedHead) {
        self.evict_head(scheme, id);
        self.evict_miss(scheme, id);
        if self.entry_limit == 0
            || self.byte_limit == 0
            || entry.sources.is_empty()
        {
            return;
        }
        self.heads
            .push_back(((scheme.to_owned(), id.to_owned()), entry));
        while self.heads.len() > HEAD_CACHE_LIMIT {
            self.heads.pop_front();
        }
    }

    fn get_miss(&mut self, scheme: &str, id: &str) -> bool {
        let Some(position) = self
            .misses
            .iter()
            .position(|((s, i), _)| s == scheme && i == id)
        else {
            return false;
        };
        let Some((key, snapshot)) = self.misses.remove(position) else {
            return false;
        };
        if snapshot.is_unchanged() {
            self.misses.push_back((key, snapshot));
            true
        } else {
            false
        }
    }

    fn insert_miss(
        &mut self,
        scheme: &str,
        id: &str,
        snapshot: ProviderTreeSnapshot,
    ) {
        self.evict_miss(scheme, id);
        if self.entry_limit == 0 || self.byte_limit == 0 {
            return;
        }
        self.misses
            .push_back(((scheme.to_owned(), id.to_owned()), snapshot));
        while self.misses.len() > NEGATIVE_HEAD_CACHE_LIMIT {
            self.misses.pop_front();
        }
    }

    pub fn get_or_load_for_locate_with(
        &mut self,
        scheme: &str,
        open_provider: impl FnOnce() -> Box<dyn Provider>,
        session: &Session,
        zh: bool,
        warnings: &mut impl Write,
    ) -> crate::Result<(Arc<SessionData>, String)> {
        if let Some(cached) = self.get(scheme, &session.id, zh) {
            if !cached.warnings.is_empty() {
                warnings.write_all(&cached.warnings)?;
            }
            return Ok((Arc::clone(&cached.data), cached.revision.clone()));
        }
        let provider = open_provider();
        let sources = snapshot_sources(provider.change_sources(session));
        let mut incomplete = false;
        let mut warning_capture = WarningCapture::new(warnings);
        let data = Arc::new(read(
            provider.as_ref(),
            session,
            &mut incomplete,
            zh,
            &mut warning_capture,
        )?);
        let (revision, bytes) = context::revision_and_bytes(&data)?;
        let _ = self.insert(
            scheme,
            &session.id,
            CacheInsert {
                sources,
                data: Arc::clone(&data),
                revision: revision.clone(),
                bytes,
                incomplete,
                warnings: warning_capture.captured,
                zh,
            },
        );
        Ok((data, revision))
    }
}

struct WarningCapture<'a, W: ?Sized> {
    inner: &'a mut W,
    captured: Vec<u8>,
}

impl<'a, W: ?Sized> WarningCapture<'a, W> {
    const fn new(inner: &'a mut W) -> Self {
        Self {
            inner,
            captured: Vec::new(),
        }
    }
}

impl<W: Write + ?Sized> Write for WarningCapture<'_, W> {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        let written = self.inner.write(buf)?;
        self.captured.extend_from_slice(&buf[..written]);
        Ok(written)
    }

    fn flush(&mut self) -> std::io::Result<()> {
        self.inner.flush()
    }
}

#[derive(Serialize)]
struct ContextEnvelope<'a> {
    schema_version: u8,
    kind: &'static str,
    status: &'static str,
    data: ContextData<'a>,
}

#[derive(Serialize)]
struct ContextData<'a> {
    uri: &'a str,
    locator: &'a str,
    total_messages: usize,
    start: usize,
    end: usize,
    messages: Vec<ContextMessage<'a>>,
}

#[derive(Serialize)]
struct ContextMessage<'a> {
    position: usize,
    message: &'a Message,
}

struct DiskCacheHeader {
    revision: String,
    incomplete: bool,
    extra_flags: u8,
    warnings: Vec<u8>,
    total_messages: usize,
    expected_file_len: u64,
}

struct DiskSourceStat {
    path: PathBuf,
    modified: Option<i128>,
    changed: Option<i128>,
    size: Option<u64>,
}

impl DiskSourceStat {
    fn is_valid(&self) -> bool {
        let current = session_cache::stat_path(&self.path);
        current.0.map(system_time_to_nanos) == self.modified
            && current.1 == self.changed
            && current.2 == self.size
    }
}

pub fn cache_path(filename: &str) -> Option<PathBuf> {
    let root = if let Some(value) =
        std::env::var_os("XDG_CACHE_HOME").filter(|value| !value.is_empty())
    {
        PathBuf::from(value)
    } else {
        let home = if cfg!(windows) {
            std::env::var_os("USERPROFILE").or_else(|| std::env::var_os("HOME"))
        } else {
            std::env::var_os("HOME")
        }
        .filter(|value| !value.is_empty())?;
        PathBuf::from(home).join(".cache")
    };
    Some(root.join("agent-dump").join(filename))
}

fn disk_cache_dir() -> Option<PathBuf> {
    cache_path("read-cache")
}

fn disk_cache_file_path(
    dir: &Path,
    scheme: &str,
    source_root: &Path,
    id: &str,
    suffix: &str,
) -> PathBuf {
    let key = format!("{scheme}\0{}\0{id}", path_text(source_root));
    let digest = private_files::sha256_hex(key.as_bytes());
    dir.join(format!("{digest}.{suffix}.adrc"))
}

fn write_u8(w: &mut impl Write, v: u8) -> std::io::Result<()> {
    w.write_all(&[v])
}

fn write_u32(w: &mut impl Write, v: u32) -> std::io::Result<()> {
    w.write_all(&v.to_le_bytes())
}

fn write_u64(w: &mut impl Write, v: u64) -> std::io::Result<()> {
    w.write_all(&v.to_le_bytes())
}

fn write_i64(w: &mut impl Write, v: i64) -> std::io::Result<()> {
    w.write_all(&v.to_le_bytes())
}

fn write_i128(w: &mut impl Write, v: i128) -> std::io::Result<()> {
    w.write_all(&v.to_le_bytes())
}

fn write_bytes_prefixed(
    w: &mut impl Write,
    bytes: &[u8],
) -> std::io::Result<()> {
    let len = u32::try_from(bytes.len())
        .map_err(|_| std::io::Error::other("length exceeds u32"))?;
    write_u32(w, len)?;
    w.write_all(bytes)
}

fn read_u8(r: &mut impl Read) -> Option<u8> {
    let mut b = [0u8; 1];
    r.read_exact(&mut b).ok()?;
    Some(b[0])
}

fn read_u32(r: &mut impl Read) -> Option<u32> {
    let mut b = [0u8; 4];
    r.read_exact(&mut b).ok()?;
    Some(u32::from_le_bytes(b))
}

fn read_u64(r: &mut impl Read) -> Option<u64> {
    let mut b = [0u8; 8];
    r.read_exact(&mut b).ok()?;
    Some(u64::from_le_bytes(b))
}

fn read_i128(r: &mut impl Read) -> Option<i128> {
    let mut b = [0u8; 16];
    r.read_exact(&mut b).ok()?;
    Some(i128::from_le_bytes(b))
}

fn read_bytes_prefixed(r: &mut impl Read, max_len: usize) -> Option<Vec<u8>> {
    let len = usize::try_from(read_u32(r)?).ok()?;
    if len > max_len {
        return None;
    }
    let mut buf = vec![0u8; len];
    r.read_exact(&mut buf).ok()?;
    Some(buf)
}

fn read_string_prefixed(r: &mut impl Read, max_len: usize) -> Option<String> {
    String::from_utf8(read_bytes_prefixed(r, max_len)?).ok()
}

struct DiskHeaderWrite<'a> {
    magic: [u8; 8],
    scheme: &'a str,
    source_root: &'a Path,
    id: &'a str,
    revision: &'a str,
    incomplete: bool,
    zh: bool,
    extra_flags: u8,
    warnings: &'a [u8],
    sources: &'a [SourceStat],
    total_messages: usize,
    expected_file_len: u64,
}

fn write_disk_header(
    w: &mut impl Write,
    header: &DiskHeaderWrite<'_>,
) -> std::io::Result<()> {
    w.write_all(&header.magic)?;
    write_bytes_prefixed(w, header.scheme.as_bytes())?;
    write_bytes_prefixed(w, path_text(header.source_root).as_bytes())?;
    write_bytes_prefixed(w, header.id.as_bytes())?;
    write_bytes_prefixed(w, header.revision.as_bytes())?;
    let flags = if header.incomplete {
        HEADER_FLAG_INCOMPLETE
    } else {
        0
    } | if header.zh { HEADER_FLAG_ZH } else { 0 }
        | (header.extra_flags & !(HEADER_FLAG_INCOMPLETE | HEADER_FLAG_ZH));
    write_u8(w, flags)?;
    write_bytes_prefixed(w, header.warnings)?;
    let source_count = u32::try_from(header.sources.len())
        .map_err(|_| std::io::Error::other("too many sources"))?;
    write_u32(w, source_count)?;
    for source in header.sources {
        write_bytes_prefixed(w, path_text(&source.path).as_bytes())?;
        match source.stat.0 {
            Some(modified) => {
                write_u8(w, 1)?;
                write_i128(w, system_time_to_nanos(modified))?;
            }
            None => write_u8(w, 0)?,
        }
        match source.stat.1 {
            Some(changed) => {
                write_u8(w, 1)?;
                write_i128(w, changed)?;
            }
            None => write_u8(w, 0)?,
        }
        match source.stat.2 {
            Some(size) => {
                write_u8(w, 1)?;
                write_u64(w, size)?;
            }
            None => write_u8(w, 0)?,
        }
    }
    write_u64(w, header.total_messages as u64)?;
    write_u64(w, header.expected_file_len)?;
    Ok(())
}

fn read_and_validate_disk_header(
    file: &mut File,
    expected_magic: [u8; 8],
    expected_scheme: &str,
    expected_root: &Path,
    expected_id: &str,
    zh: bool,
) -> Option<(DiskCacheHeader, u64)> {
    let file_len = file.metadata().ok()?.len();
    if file_len > DISK_CACHE_MAX_BYTES {
        return None;
    }
    let mut reader = BufReader::with_capacity(4096, &mut *file);
    let mut magic = [0u8; 8];
    reader.read_exact(&mut magic).ok()?;
    if magic != expected_magic {
        return None;
    }
    let scheme = read_string_prefixed(&mut reader, 256)?;
    let root = read_string_prefixed(&mut reader, 16_384)?;
    let id = read_string_prefixed(&mut reader, 4096)?;
    if scheme != expected_scheme
        || root != path_text(expected_root)
        || id != expected_id
    {
        return None;
    }
    let revision = read_string_prefixed(&mut reader, 256)?;
    let flags = read_u8(&mut reader)?;
    let incomplete = (flags & HEADER_FLAG_INCOMPLETE) != 0;
    let cached_zh = (flags & HEADER_FLAG_ZH) != 0;
    let extra_flags = flags & !(HEADER_FLAG_INCOMPLETE | HEADER_FLAG_ZH);
    let warnings = read_bytes_prefixed(&mut reader, 1024 * 1024)?;
    if !warnings.is_empty() && cached_zh != zh {
        return None;
    }
    let source_count = usize::try_from(read_u32(&mut reader)?).ok()?;
    if source_count == 0 || source_count > 1024 {
        return None;
    }
    let mut sources = Vec::with_capacity(source_count);
    for _ in 0..source_count {
        let path = PathBuf::from(read_string_prefixed(&mut reader, 16_384)?);
        let modified = match read_u8(&mut reader)? {
            0 => None,
            1 => Some(read_i128(&mut reader)?),
            _ => return None,
        };
        let changed = match read_u8(&mut reader)? {
            0 => None,
            1 => Some(read_i128(&mut reader)?),
            _ => return None,
        };
        let size = match read_u8(&mut reader)? {
            0 => None,
            1 => Some(read_u64(&mut reader)?),
            _ => return None,
        };
        sources.push(DiskSourceStat {
            path,
            modified,
            changed,
            size,
        });
    }
    let total_messages = usize::try_from(read_u64(&mut reader)?).ok()?;
    let expected_file_len = read_u64(&mut reader)?;
    let index_offset = reader.stream_position().ok()?;
    drop(reader);
    if expected_file_len != file_len
        || !sources.iter().all(DiskSourceStat::is_valid)
    {
        return None;
    }
    Some((
        DiskCacheHeader {
            revision,
            incomplete,
            extra_flags,
            warnings,
            total_messages,
            expected_file_len,
        },
        index_offset,
    ))
}

fn role_to_tag(role: &str) -> u8 {
    STANDARD_ROLES
        .iter()
        .position(|&candidate| candidate == role)
        .and_then(|idx| u8::try_from(idx).ok())
        .unwrap_or(255)
}

fn tag_to_role(tag: u8) -> Option<&'static str> {
    STANDARD_ROLES.get(usize::from(tag)).copied()
}

fn create_private_temp_file(dir: &Path) -> Option<(PathBuf, File)> {
    private_files::ensure_directory(dir).ok()?;
    let tmp_path = dir.join(format!(".adrc-{}.tmp", uuid::Uuid::new_v4()));
    let mut options = OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let file = options.open(&tmp_path).ok()?;
    Some((tmp_path, file))
}

fn prune_disk_cache_dir(dir: &Path, keep: &Path) {
    let Ok(read_dir) = std::fs::read_dir(dir) else {
        return;
    };
    let mut files: Vec<(PathBuf, u64, SystemTime)> = Vec::new();
    let mut total_bytes = 0u64;
    for entry in read_dir.flatten() {
        let path = entry.path();
        let is_cache = path
            .extension()
            .is_some_and(|ext| ext.eq_ignore_ascii_case("adrc"));
        if !is_cache {
            continue;
        }
        let Ok(meta) = entry.metadata() else {
            continue;
        };
        if !meta.is_file() {
            continue;
        }
        let size = meta.len();
        let modified = meta.modified().unwrap_or(SystemTime::UNIX_EPOCH);
        total_bytes = total_bytes.saturating_add(size);
        files.push((path, size, modified));
    }
    if files.len() <= DISK_CACHE_MAX_ENTRIES
        && total_bytes <= DISK_CACHE_MAX_BYTES
    {
        return;
    }
    files.sort_by_key(|(_, _, modified)| *modified);
    let mut count = files.len();
    for (path, size, _) in files {
        if count <= DISK_CACHE_MAX_ENTRIES
            && total_bytes <= DISK_CACHE_MAX_BYTES
        {
            break;
        }
        if path == keep {
            continue;
        }
        if std::fs::remove_file(&path).is_ok() {
            count -= 1;
            total_bytes = total_bytes.saturating_sub(size);
        }
    }
}

fn can_write_disk_cache(dir: &Path) -> bool {
    !registry::inside_source(dir).unwrap_or(true)
}

struct SlidingBlockReader {
    file: File,
    file_len: u64,
    payload_start: u64,
    block_start: u64,
    block: Vec<u8>,
}

impl SlidingBlockReader {
    const fn new(file: File, file_len: u64, payload_start: u64) -> Self {
        Self {
            file,
            file_len,
            payload_start,
            block_start: 0,
            block: Vec::new(),
        }
    }

    fn read_small_slice(
        &mut self,
        offset: u64,
        len: usize,
        order: query_read::Order,
    ) -> Result<&[u8], query_read::IndexedStoreError> {
        let end = offset
            .checked_add(len as u64)
            .ok_or(query_read::IndexedStoreError::Corrupt)?;
        if offset < self.payload_start || end > self.file_len {
            return Err(query_read::IndexedStoreError::Corrupt);
        }
        let block_end =
            self.block_start.saturating_add(self.block.len() as u64);
        if !self.block.is_empty()
            && offset >= self.block_start
            && end <= block_end
        {
            let rel = usize::try_from(offset - self.block_start)
                .map_err(|_| query_read::IndexedStoreError::Corrupt)?;
            return Ok(&self.block[rel..rel + len]);
        }
        let (win_start, win_end) = if len > DISK_SLIDING_MAX_RECORD_BYTES {
            (offset, end)
        } else {
            match order {
                query_read::Order::Asc => (
                    offset,
                    offset
                        .saturating_add(DISK_SLIDING_BLOCK_BYTES as u64)
                        .min(self.file_len)
                        .max(end),
                ),
                query_read::Order::Desc => {
                    let start = end
                        .saturating_sub(DISK_SLIDING_BLOCK_BYTES as u64)
                        .max(self.payload_start)
                        .min(offset);
                    (start, end)
                }
            }
        };
        let win_len = usize::try_from(win_end - win_start)
            .map_err(|_| query_read::IndexedStoreError::Corrupt)?;
        self.block.resize(win_len, 0);
        self.file
            .seek(SeekFrom::Start(win_start))
            .map_err(|_| query_read::IndexedStoreError::Corrupt)?;
        self.file
            .read_exact(&mut self.block)
            .map_err(|_| query_read::IndexedStoreError::Corrupt)?;
        self.block_start = win_start;
        let rel = usize::try_from(offset - win_start)
            .map_err(|_| query_read::IndexedStoreError::Corrupt)?;
        Ok(&self.block[rel..rel + len])
    }

    fn read_exact_into(
        &mut self,
        offset: u64,
        len: usize,
        out: &mut Vec<u8>,
    ) -> Result<(), query_read::IndexedStoreError> {
        let end = offset
            .checked_add(len as u64)
            .ok_or(query_read::IndexedStoreError::Corrupt)?;
        if offset < self.payload_start || end > self.file_len {
            return Err(query_read::IndexedStoreError::Corrupt);
        }
        let block_end =
            self.block_start.saturating_add(self.block.len() as u64);
        if !self.block.is_empty()
            && offset >= self.block_start
            && end <= block_end
        {
            let rel = usize::try_from(offset - self.block_start)
                .map_err(|_| query_read::IndexedStoreError::Corrupt)?;
            out.clear();
            out.extend_from_slice(&self.block[rel..rel + len]);
            return Ok(());
        }
        out.resize(len, 0);
        if len == 0 {
            return Ok(());
        }
        self.file
            .seek(SeekFrom::Start(offset))
            .map_err(|_| query_read::IndexedStoreError::Corrupt)?;
        self.file
            .read_exact(out)
            .map_err(|_| query_read::IndexedStoreError::Corrupt)?;
        Ok(())
    }
}

struct ReadIndexEntry {
    role_tag: u8,
    msg_flags: u8,
    rec_offset: u64,
    rec_len: u32,
    min_micros: i64,
    max_micros: i64,
}

struct DetailsIndexEntry {
    role_tag: u8,
    det_flags: u8,
    safe_chars: u32,
    body_offset: u64,
    body_len: u32,
    meta_len: u32,
}

fn read_u8_slice(raw: &mut &[u8]) -> Option<u8> {
    let (&first, rest) = raw.split_first()?;
    *raw = rest;
    Some(first)
}

fn read_u32_slice(raw: &mut &[u8]) -> Option<u32> {
    let (head, rest) = raw.split_at_checked(4)?;
    *raw = rest;
    Some(u32::from_le_bytes(head.try_into().unwrap()))
}

fn read_u64_slice(raw: &mut &[u8]) -> Option<u64> {
    let (head, rest) = raw.split_at_checked(8)?;
    *raw = rest;
    Some(u64::from_le_bytes(head.try_into().unwrap()))
}

fn read_i64_slice(raw: &mut &[u8]) -> Option<i64> {
    let (head, rest) = raw.split_at_checked(8)?;
    *raw = rest;
    Some(i64::from_le_bytes(head.try_into().unwrap()))
}

fn read_str_prefixed_slice<'a>(
    raw: &mut &'a [u8],
    max_len: usize,
) -> Option<&'a str> {
    let len = usize::try_from(read_u32_slice(raw)?).ok()?;
    if len > max_len {
        return None;
    }
    let (head, rest) = raw.split_at_checked(len)?;
    *raw = rest;
    std::str::from_utf8(head).ok()
}

fn write_small_visible_record(
    writer: &mut impl Write,
    rec_buf: &mut Vec<u8>,
    role_tag: u8,
    role: &str,
    segments: &[(
        std::borrow::Cow<'_, str>,
        Option<agent_dump_core::session::timestamp::Timestamp>,
    )],
    payload_pos: u64,
) -> std::io::Result<(u8, u32, u64)> {
    let has_unsafe = segments
        .iter()
        .any(|(s, _)| query_read::has_unsafe_bytes_fast(s));
    let non_empty = match segments {
        [] => false,
        [(only, _)] => {
            if has_unsafe {
                query_read::analyze_for_store(only, false).safe_chars > 0
            } else {
                !only.is_empty()
            }
        }
        _ => true,
    };
    let mut flags = 0u8;
    if has_unsafe {
        flags |= READ_MSG_HAS_UNSAFE;
    }
    if non_empty {
        flags |= READ_MSG_NON_EMPTY;
    }
    rec_buf.clear();
    if role_tag == 255 {
        write_bytes_prefixed(rec_buf, role.as_bytes())?;
    }
    let seg_count = u32::try_from(segments.len())
        .map_err(|_| std::io::Error::other("too many segments"))?;
    write_u32(rec_buf, seg_count)?;
    for (seg_text, time) in segments {
        match time {
            Some(ts) => {
                write_u8(rec_buf, 1)?;
                write_i64(rec_buf, ts.as_microsecond())?;
            }
            None => write_u8(rec_buf, 0)?,
        }
        write_bytes_prefixed(rec_buf, seg_text.as_bytes())?;
    }
    let rec_len = u32::try_from(rec_buf.len())
        .map_err(|_| std::io::Error::other("record too large"))?;
    writer.write_all(rec_buf)?;
    Ok((
        flags,
        rec_len,
        payload_pos.saturating_add(rec_buf.len() as u64),
    ))
}

fn write_large_visible_record(
    writer: &mut impl Write,
    rec_buf: &mut Vec<u8>,
    role_tag: u8,
    role: &str,
    segments: &[(
        std::borrow::Cow<'_, str>,
        Option<agent_dump_core::session::timestamp::Timestamp>,
    )],
    payload_pos: u64,
) -> std::io::Result<(u8, u32, u64)> {
    let mut flags = READ_MSG_INDEXED_SEGMENTS;
    let metas: Vec<query_read::SegmentMeta> = segments
        .iter()
        .map(|(s, _)| query_read::analyze_for_store(s, true))
        .collect();
    if metas.iter().any(|m| m.has_unsafe) {
        flags |= READ_MSG_HAS_UNSAFE;
    }
    let non_empty = match metas.as_slice() {
        [] => false,
        [only] => only.safe_chars > 0,
        _ => true,
    };
    if non_empty {
        flags |= READ_MSG_NON_EMPTY;
    }
    let mut meta_size = if role_tag == 255 { 4 + role.len() } else { 0 } + 4;
    for ((_, time), meta) in segments.iter().zip(metas.iter()) {
        meta_size += 1
            + if time.is_some() { 8 } else { 0 }
            + 8
            + 4
            + 4
            + 1
            + 4
            + meta.checkpoints.len() * 4;
    }
    let mut seg_text_pos = payload_pos.saturating_add(meta_size as u64);
    rec_buf.clear();
    rec_buf.reserve(meta_size);
    if role_tag == 255 {
        write_bytes_prefixed(rec_buf, role.as_bytes())?;
    }
    let seg_count = u32::try_from(segments.len())
        .map_err(|_| std::io::Error::other("too many segments"))?;
    write_u32(rec_buf, seg_count)?;
    for ((seg_text, time), meta) in segments.iter().zip(metas.iter()) {
        match time {
            Some(ts) => {
                write_u8(rec_buf, 1)?;
                write_i64(rec_buf, ts.as_microsecond())?;
            }
            None => write_u8(rec_buf, 0)?,
        }
        let text_len = u32::try_from(seg_text.len())
            .map_err(|_| std::io::Error::other("seg too large"))?;
        let safe_chars = u32::try_from(meta.safe_chars)
            .map_err(|_| std::io::Error::other("seg too large"))?;
        let seg_flags = if meta.all_safe_ascii {
            SEG_FLAG_ALL_SAFE_ASCII
        } else {
            0
        } | if meta.has_unsafe {
            SEG_FLAG_HAS_UNSAFE
        } else {
            0
        };
        let cp_count = u32::try_from(meta.checkpoints.len())
            .map_err(|_| std::io::Error::other("too many cps"))?;
        write_u64(rec_buf, seg_text_pos)?;
        write_u32(rec_buf, text_len)?;
        write_u32(rec_buf, safe_chars)?;
        write_u8(rec_buf, seg_flags)?;
        write_u32(rec_buf, cp_count)?;
        for &cp in &meta.checkpoints {
            write_u32(rec_buf, cp)?;
        }
        seg_text_pos = seg_text_pos.saturating_add(seg_text.len() as u64);
    }
    debug_assert_eq!(rec_buf.len(), meta_size);
    let rec_len = u32::try_from(rec_buf.len())
        .map_err(|_| std::io::Error::other("meta too large"))?;
    writer.write_all(rec_buf)?;
    for (seg_text, _) in segments {
        writer.write_all(seg_text.as_bytes())?;
    }
    Ok((flags, rec_len, seg_text_pos))
}

fn session_has_extra_details(data: &SessionData) -> bool {
    data.messages.iter().any(|message| {
        message.parts.iter().any(|p| {
            matches!(p, Part::Reasoning(_) | Part::Plan(_) | Part::Tool(_))
        })
    })
}

#[allow(clippy::too_many_arguments)]
fn write_disk_read_cache(
    dir: &Path,
    scheme: &str,
    source_root: &Path,
    id: &str,
    revision: &str,
    incomplete: bool,
    zh: bool,
    warnings: &[u8],
    sources: &[SourceStat],
    data: &SessionData,
    no_extra_details: bool,
) {
    if sources.is_empty()
        || data.messages.is_empty()
        || !can_write_disk_cache(dir)
    {
        return;
    }
    let Some((tmp_path, mut file)) = create_private_temp_file(dir) else {
        return;
    };
    let extra_flags = if no_extra_details {
        HEADER_FLAG_NO_EXTRA_DETAILS
    } else {
        0
    };
    let result = (|| -> std::io::Result<u64> {
        let mut header_buf = Vec::with_capacity(512);
        write_disk_header(
            &mut header_buf,
            &DiskHeaderWrite {
                magic: *DISK_CACHE_MAGIC_READ,
                scheme,
                source_root,
                id,
                revision,
                incomplete,
                zh,
                extra_flags,
                warnings,
                sources,
                total_messages: data.messages.len(),
                expected_file_len: 0,
            },
        )?;
        let index_offset = header_buf.len() as u64;
        let index_size = data.messages.len() * READ_INDEX_ENTRY_BYTES;
        let mut index_buf = vec![0u8; index_size];
        let mut payload_pos = index_offset + index_size as u64;

        file.write_all(&header_buf)?;
        file.write_all(&index_buf)?;
        let mut writer = BufWriter::with_capacity(64 * 1024, &mut file);
        let mut rec_buf = Vec::with_capacity(4096);

        for (idx, message) in data.messages.iter().enumerate() {
            let role_tag = role_to_tag(&message.role);
            let segments = transcript::visible_segments(message);
            let mut has_dated = false;
            let mut min_micros = i64::MAX;
            let mut max_micros = i64::MIN;
            let mut total_text_bytes = 0usize;
            for (seg_text, time) in &segments {
                total_text_bytes =
                    total_text_bytes.saturating_add(seg_text.len());
                if let Some(ts) = time {
                    let micros = ts.as_microsecond();
                    has_dated = true;
                    min_micros = min_micros.min(micros);
                    max_micros = max_micros.max(micros);
                }
            }
            if !has_dated {
                min_micros = 0;
                max_micros = 0;
            }

            let mut msg_flags = if has_dated { READ_MSG_HAS_DATED } else { 0 };
            let rec_offset = payload_pos;
            let (extra_msg_flags, rec_len, next_pos) =
                if total_text_bytes < query_read::CHECKPOINT_MIN_BYTES {
                    write_small_visible_record(
                        &mut writer,
                        &mut rec_buf,
                        role_tag,
                        &message.role,
                        &segments,
                        payload_pos,
                    )?
                } else {
                    write_large_visible_record(
                        &mut writer,
                        &mut rec_buf,
                        role_tag,
                        &message.role,
                        &segments,
                        payload_pos,
                    )?
                };
            msg_flags |= extra_msg_flags;
            payload_pos = next_pos;

            if payload_pos > DISK_CACHE_MAX_BYTES {
                return Err(std::io::Error::other("cache entry exceeds limit"));
            }

            let slot = &mut index_buf[idx * READ_INDEX_ENTRY_BYTES
                ..(idx + 1) * READ_INDEX_ENTRY_BYTES];
            slot[0] = role_tag;
            slot[1] = msg_flags;
            slot[2..4].copy_from_slice(&0u16.to_le_bytes());
            slot[4..12].copy_from_slice(&rec_offset.to_le_bytes());
            slot[12..16].copy_from_slice(&rec_len.to_le_bytes());
            slot[16..24].copy_from_slice(&min_micros.to_le_bytes());
            slot[24..32].copy_from_slice(&max_micros.to_le_bytes());
        }
        writer.flush()?;
        drop(writer);
        header_buf.clear();
        write_disk_header(
            &mut header_buf,
            &DiskHeaderWrite {
                magic: *DISK_CACHE_MAGIC_READ,
                scheme,
                source_root,
                id,
                revision,
                incomplete,
                zh,
                extra_flags,
                warnings,
                sources,
                total_messages: data.messages.len(),
                expected_file_len: payload_pos,
            },
        )?;
        debug_assert_eq!(header_buf.len() as u64, index_offset);
        file.seek(SeekFrom::Start(0))?;
        file.write_all(&header_buf)?;
        file.write_all(&index_buf)?;
        file.flush()?;
        Ok(payload_pos)
    })();
    drop(file);
    match result {
        Ok(size) if size <= DISK_CACHE_MAX_BYTES => {
            let final_path = disk_cache_file_path(
                dir,
                scheme,
                source_root,
                id,
                DISK_CACHE_SUFFIX_READ,
            );
            if std::fs::rename(&tmp_path, &final_path).is_ok() {
                prune_disk_cache_dir(dir, &final_path);
            } else {
                let _ = std::fs::remove_file(&tmp_path);
            }
        }
        _ => {
            let _ = std::fs::remove_file(&tmp_path);
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn write_disk_details_cache(
    dir: &Path,
    scheme: &str,
    source_root: &Path,
    id: &str,
    revision: &str,
    incomplete: bool,
    zh: bool,
    warnings: &[u8],
    sources: &[SourceStat],
    data: &SessionData,
) {
    if sources.is_empty()
        || data.messages.is_empty()
        || !can_write_disk_cache(dir)
    {
        return;
    }
    let Some((tmp_path, mut file)) = create_private_temp_file(dir) else {
        return;
    };
    let result = (|| -> std::io::Result<u64> {
        let mut header_buf = Vec::with_capacity(512);
        write_disk_header(
            &mut header_buf,
            &DiskHeaderWrite {
                magic: *DISK_CACHE_MAGIC_DETAILS,
                scheme,
                source_root,
                id,
                revision,
                incomplete,
                zh,
                extra_flags: 0,
                warnings,
                sources,
                total_messages: data.messages.len(),
                expected_file_len: 0,
            },
        )?;
        let index_offset = header_buf.len() as u64;
        let index_size = data.messages.len() * DETAILS_INDEX_ENTRY_BYTES;
        let mut index_buf = vec![0u8; index_size];
        let mut payload_pos = index_offset + index_size as u64;

        file.write_all(&header_buf)?;
        file.write_all(&index_buf)?;
        let mut writer = BufWriter::with_capacity(64 * 1024, &mut file);
        let mut raw_buf = Vec::with_capacity(4096);
        let mut safe_buf = String::new();
        let mut meta_buf = Vec::with_capacity(256);

        for (idx, message) in data.messages.iter().enumerate() {
            let role_tag = role_to_tag(&message.role);
            let body = render::reader_message_with_scratch(
                message,
                true,
                &mut raw_buf,
                &mut safe_buf,
            );
            let meta = query_read::analyze_already_safe_for_store(body, true);
            let mut det_flags = 0u8;
            if meta.all_safe_ascii {
                det_flags |= DETAILS_MSG_ALL_SAFE_ASCII;
            }
            if !meta.checkpoints.is_empty() {
                det_flags |= DETAILS_MSG_HAS_CHECKPOINTS;
            }
            meta_buf.clear();
            if role_tag == 255 {
                write_bytes_prefixed(&mut meta_buf, message.role.as_bytes())?;
            }
            if !meta.checkpoints.is_empty() {
                let cp_count = u32::try_from(meta.checkpoints.len())
                    .map_err(|_| std::io::Error::other("too many cps"))?;
                write_u32(&mut meta_buf, cp_count)?;
                for &cp in &meta.checkpoints {
                    write_u32(&mut meta_buf, cp)?;
                }
            }
            let body_offset = payload_pos;
            let meta_len = u32::try_from(meta_buf.len())
                .map_err(|_| std::io::Error::other("meta too large"))?;
            let body_len = u32::try_from(body.len())
                .map_err(|_| std::io::Error::other("body too large"))?;
            let safe_chars = u32::try_from(meta.safe_chars)
                .map_err(|_| std::io::Error::other("body too large"))?;
            writer.write_all(&meta_buf)?;
            writer.write_all(body.as_bytes())?;
            payload_pos = payload_pos
                .saturating_add(meta_buf.len() as u64)
                .saturating_add(body.len() as u64);

            // Release oversized scratch buffers after huge tool messages to bound RSS.
            if raw_buf.capacity() > 4 * 1024 * 1024 {
                raw_buf = Vec::new();
            }
            if safe_buf.capacity() > 4 * 1024 * 1024 {
                safe_buf = String::new();
            }

            if payload_pos > DISK_CACHE_MAX_BYTES {
                return Err(std::io::Error::other("cache entry exceeds limit"));
            }

            let slot = &mut index_buf[idx * DETAILS_INDEX_ENTRY_BYTES
                ..(idx + 1) * DETAILS_INDEX_ENTRY_BYTES];
            slot[0] = role_tag;
            slot[1] = det_flags;
            slot[2..4].copy_from_slice(&0u16.to_le_bytes());
            slot[4..8].copy_from_slice(&safe_chars.to_le_bytes());
            slot[8..16].copy_from_slice(&body_offset.to_le_bytes());
            slot[16..20].copy_from_slice(&body_len.to_le_bytes());
            slot[20..24].copy_from_slice(&meta_len.to_le_bytes());
        }
        writer.flush()?;
        drop(writer);
        header_buf.clear();
        write_disk_header(
            &mut header_buf,
            &DiskHeaderWrite {
                magic: *DISK_CACHE_MAGIC_DETAILS,
                scheme,
                source_root,
                id,
                revision,
                incomplete,
                zh,
                extra_flags: 0,
                warnings,
                sources,
                total_messages: data.messages.len(),
                expected_file_len: payload_pos,
            },
        )?;
        debug_assert_eq!(header_buf.len() as u64, index_offset);
        file.seek(SeekFrom::Start(0))?;
        file.write_all(&header_buf)?;
        file.write_all(&index_buf)?;
        file.flush()?;
        Ok(payload_pos)
    })();
    drop(file);
    match result {
        Ok(size) if size <= DISK_CACHE_MAX_BYTES => {
            let final_path = disk_cache_file_path(
                dir,
                scheme,
                source_root,
                id,
                DISK_CACHE_SUFFIX_DETAILS,
            );
            if std::fs::rename(&tmp_path, &final_path).is_ok() {
                prune_disk_cache_dir(dir, &final_path);
            } else {
                let _ = std::fs::remove_file(&tmp_path);
            }
        }
        _ => {
            let _ = std::fs::remove_file(&tmp_path);
        }
    }
}

struct DiskVisibleStore {
    entries: Vec<ReadIndexEntry>,
    reader: SlidingBlockReader,
    meta_buf: Vec<u8>,
    last_large: Option<(usize, Vec<(u64, u32)>)>,
}

impl DiskVisibleStore {
    fn open(
        mut file: File,
        index_offset: u64,
        total_messages: usize,
        file_len: u64,
    ) -> Option<Self> {
        let index_bytes = total_messages.checked_mul(READ_INDEX_ENTRY_BYTES)?;
        let index_end = index_offset.checked_add(index_bytes as u64)?;
        if index_end > file_len {
            return None;
        }
        file.seek(SeekFrom::Start(index_offset)).ok()?;
        let mut entries = Vec::with_capacity(total_messages);
        let chunk_entries = (64 * 1024) / READ_INDEX_ENTRY_BYTES;
        let mut buf = vec![0u8; chunk_entries * READ_INDEX_ENTRY_BYTES];
        let mut remaining = total_messages;
        while remaining > 0 {
            let take = remaining.min(chunk_entries);
            let slice = &mut buf[..take * READ_INDEX_ENTRY_BYTES];
            file.read_exact(slice).ok()?;
            for chunk in slice.chunks_exact(READ_INDEX_ENTRY_BYTES) {
                let reserved =
                    u16::from_le_bytes(chunk[2..4].try_into().unwrap());
                if reserved != 0 {
                    return None;
                }
                let rec_offset =
                    u64::from_le_bytes(chunk[4..12].try_into().unwrap());
                let rec_len =
                    u32::from_le_bytes(chunk[12..16].try_into().unwrap());
                if rec_offset < index_end
                    || rec_offset.checked_add(u64::from(rec_len))? > file_len
                {
                    return None;
                }
                entries.push(ReadIndexEntry {
                    role_tag: chunk[0],
                    msg_flags: chunk[1],
                    rec_offset,
                    rec_len,
                    min_micros: i64::from_le_bytes(
                        chunk[16..24].try_into().unwrap(),
                    ),
                    max_micros: i64::from_le_bytes(
                        chunk[24..32].try_into().unwrap(),
                    ),
                });
            }
            remaining -= take;
        }
        Some(Self {
            entries,
            reader: SlidingBlockReader::new(file, file_len, index_end),
            meta_buf: Vec::new(),
            last_large: None,
        })
    }
}

impl query_read::IndexedReadStore for DiskVisibleStore {
    fn prefilter(
        &self,
        msg_idx: usize,
        wanted_role: Option<&str>,
        date_bounds: Option<(Option<i64>, Option<i64>)>,
    ) -> query_read::Prefilter {
        let Some(entry) = self.entries.get(msg_idx) else {
            return query_read::Prefilter::Check;
        };
        if (entry.msg_flags & READ_MSG_NON_EMPTY) == 0 {
            return query_read::Prefilter::Skip;
        }
        if let Some(wanted) = wanted_role
            && let Some(known) = tag_to_role(entry.role_tag)
            && known != wanted
        {
            return query_read::Prefilter::Skip;
        }
        if let Some((since_lo, until_hi_excl)) = date_bounds {
            if (entry.msg_flags & READ_MSG_HAS_DATED) == 0 {
                return query_read::Prefilter::Skip;
            }
            if let Some(lo) = since_lo
                && entry.max_micros < lo
            {
                return query_read::Prefilter::Skip;
            }
            if let Some(hi) = until_hi_excl
                && entry.min_micros >= hi
            {
                return query_read::Prefilter::Skip;
            }
        }
        query_read::Prefilter::Check
    }

    fn load_message(
        &mut self,
        msg_idx: usize,
        order: query_read::Order,
    ) -> Result<query_read::IndexedMessage<'_>, query_read::IndexedStoreError>
    {
        let entry = self
            .entries
            .get(msg_idx)
            .ok_or(query_read::IndexedStoreError::Corrupt)?;
        let role_tag = entry.role_tag;
        let msg_flags = entry.msg_flags;
        let rec_offset = entry.rec_offset;
        let rec_len = entry.rec_len as usize;

        if (msg_flags & READ_MSG_INDEXED_SEGMENTS) != 0 {
            self.reader.read_exact_into(
                rec_offset,
                rec_len,
                &mut self.meta_buf,
            )?;
            let mut raw = self.meta_buf.as_slice();
            let role = if let Some(known) = tag_to_role(role_tag) {
                known.to_owned()
            } else {
                read_str_prefixed_slice(&mut raw, 1024)
                    .ok_or(query_read::IndexedStoreError::Corrupt)?
                    .to_owned()
            };
            let seg_count = usize::try_from(
                read_u32_slice(&mut raw)
                    .ok_or(query_read::IndexedStoreError::Corrupt)?,
            )
            .map_err(|_| query_read::IndexedStoreError::Corrupt)?;
            if seg_count > 100_000 {
                return Err(query_read::IndexedStoreError::Corrupt);
            }
            let mut segments = Vec::with_capacity(seg_count);
            let mut spans = Vec::with_capacity(seg_count);
            for _ in 0..seg_count {
                let time_micros = match read_u8_slice(&mut raw)
                    .ok_or(query_read::IndexedStoreError::Corrupt)?
                {
                    0 => None,
                    1 => Some(
                        read_i64_slice(&mut raw)
                            .ok_or(query_read::IndexedStoreError::Corrupt)?,
                    ),
                    _ => return Err(query_read::IndexedStoreError::Corrupt),
                };
                let text_offset = read_u64_slice(&mut raw)
                    .ok_or(query_read::IndexedStoreError::Corrupt)?;
                let byte_len = read_u32_slice(&mut raw)
                    .ok_or(query_read::IndexedStoreError::Corrupt)?;
                if text_offset < self.reader.payload_start
                    || text_offset
                        .checked_add(u64::from(byte_len))
                        .is_none_or(|end| end > self.reader.file_len)
                {
                    return Err(query_read::IndexedStoreError::Corrupt);
                }
                let safe_chars = usize::try_from(
                    read_u32_slice(&mut raw)
                        .ok_or(query_read::IndexedStoreError::Corrupt)?,
                )
                .map_err(|_| query_read::IndexedStoreError::Corrupt)?;
                let seg_flags = read_u8_slice(&mut raw)
                    .ok_or(query_read::IndexedStoreError::Corrupt)?;
                let cp_count = usize::try_from(
                    read_u32_slice(&mut raw)
                        .ok_or(query_read::IndexedStoreError::Corrupt)?,
                )
                .map_err(|_| query_read::IndexedStoreError::Corrupt)?;
                if cp_count.saturating_mul(4) > raw.len() {
                    return Err(query_read::IndexedStoreError::Corrupt);
                }
                let mut checkpoints = Vec::with_capacity(cp_count);
                let mut prev = 0u32;
                for _ in 0..cp_count {
                    let cp = read_u32_slice(&mut raw)
                        .ok_or(query_read::IndexedStoreError::Corrupt)?;
                    if cp < prev || cp > byte_len {
                        return Err(query_read::IndexedStoreError::Corrupt);
                    }
                    prev = cp;
                    checkpoints.push(cp);
                }
                spans.push((text_offset, byte_len));
                segments.push(query_read::IndexedSegmentMeta {
                    time_micros,
                    byte_len,
                    safe_chars,
                    all_safe_ascii: (seg_flags & SEG_FLAG_ALL_SAFE_ASCII) != 0,
                    has_unsafe: (seg_flags & SEG_FLAG_HAS_UNSAFE) != 0,
                    checkpoints,
                });
            }
            if !raw.is_empty() {
                return Err(query_read::IndexedStoreError::Corrupt);
            }
            self.last_large = Some((msg_idx, spans));
            return Ok(query_read::IndexedMessage::LargeVisible {
                role,
                segments,
            });
        }

        let mut raw =
            self.reader.read_small_slice(rec_offset, rec_len, order)?;
        let role = if let Some(known) = tag_to_role(role_tag) {
            known
        } else {
            read_str_prefixed_slice(&mut raw, 1024)
                .ok_or(query_read::IndexedStoreError::Corrupt)?
        };
        let seg_count = usize::try_from(
            read_u32_slice(&mut raw)
                .ok_or(query_read::IndexedStoreError::Corrupt)?,
        )
        .map_err(|_| query_read::IndexedStoreError::Corrupt)?;
        if seg_count > 100_000 {
            return Err(query_read::IndexedStoreError::Corrupt);
        }
        let mut segments = Vec::with_capacity(seg_count);
        for _ in 0..seg_count {
            let time_micros = match read_u8_slice(&mut raw)
                .ok_or(query_read::IndexedStoreError::Corrupt)?
            {
                0 => None,
                1 => Some(
                    read_i64_slice(&mut raw)
                        .ok_or(query_read::IndexedStoreError::Corrupt)?,
                ),
                _ => return Err(query_read::IndexedStoreError::Corrupt),
            };
            let text = read_str_prefixed_slice(&mut raw, rec_len)
                .ok_or(query_read::IndexedStoreError::Corrupt)?;
            segments.push((text, time_micros));
        }
        if !raw.is_empty() {
            return Err(query_read::IndexedStoreError::Corrupt);
        }
        Ok(query_read::IndexedMessage::SmallVisible {
            role,
            has_unsafe: (msg_flags & READ_MSG_HAS_UNSAFE) != 0,
            segments,
        })
    }

    fn read_segment_bytes(
        &mut self,
        msg_idx: usize,
        seg_idx: usize,
        byte_start: u32,
        byte_len: u32,
        out: &mut Vec<u8>,
    ) -> Result<(), query_read::IndexedStoreError> {
        let Some((cached_idx, spans)) = &self.last_large else {
            return Err(query_read::IndexedStoreError::Corrupt);
        };
        if *cached_idx != msg_idx {
            return Err(query_read::IndexedStoreError::Corrupt);
        }
        let &(text_offset, total_len) = spans
            .get(seg_idx)
            .ok_or(query_read::IndexedStoreError::Corrupt)?;
        if u64::from(byte_start).saturating_add(u64::from(byte_len))
            > u64::from(total_len)
        {
            return Err(query_read::IndexedStoreError::Corrupt);
        }
        self.reader.read_exact_into(
            text_offset.saturating_add(u64::from(byte_start)),
            byte_len as usize,
            out,
        )
    }
}

struct DiskDetailsStore {
    entries: Vec<DetailsIndexEntry>,
    reader: SlidingBlockReader,
    meta_buf: Vec<u8>,
}

impl DiskDetailsStore {
    fn open(
        mut file: File,
        index_offset: u64,
        total_messages: usize,
        file_len: u64,
    ) -> Option<Self> {
        let index_bytes =
            total_messages.checked_mul(DETAILS_INDEX_ENTRY_BYTES)?;
        let index_end = index_offset.checked_add(index_bytes as u64)?;
        if index_end > file_len {
            return None;
        }
        file.seek(SeekFrom::Start(index_offset)).ok()?;
        let mut entries = Vec::with_capacity(total_messages);
        let chunk_entries = (64 * 1024) / DETAILS_INDEX_ENTRY_BYTES;
        let mut buf = vec![0u8; chunk_entries * DETAILS_INDEX_ENTRY_BYTES];
        let mut remaining = total_messages;
        while remaining > 0 {
            let take = remaining.min(chunk_entries);
            let slice = &mut buf[..take * DETAILS_INDEX_ENTRY_BYTES];
            file.read_exact(slice).ok()?;
            for chunk in slice.chunks_exact(DETAILS_INDEX_ENTRY_BYTES) {
                let reserved =
                    u16::from_le_bytes(chunk[2..4].try_into().unwrap());
                if reserved != 0 {
                    return None;
                }
                let safe_chars =
                    u32::from_le_bytes(chunk[4..8].try_into().unwrap());
                let body_offset =
                    u64::from_le_bytes(chunk[8..16].try_into().unwrap());
                let body_len =
                    u32::from_le_bytes(chunk[16..20].try_into().unwrap());
                let meta_len =
                    u32::from_le_bytes(chunk[20..24].try_into().unwrap());
                let total_len =
                    u64::from(meta_len).checked_add(u64::from(body_len))?;
                if body_offset < index_end
                    || body_offset.checked_add(total_len)? > file_len
                {
                    return None;
                }
                entries.push(DetailsIndexEntry {
                    role_tag: chunk[0],
                    det_flags: chunk[1],
                    safe_chars,
                    body_offset,
                    body_len,
                    meta_len,
                });
            }
            remaining -= take;
        }
        Some(Self {
            entries,
            reader: SlidingBlockReader::new(file, file_len, index_end),
            meta_buf: Vec::new(),
        })
    }
}

impl query_read::IndexedReadStore for DiskDetailsStore {
    fn prefilter(
        &self,
        msg_idx: usize,
        wanted_role: Option<&str>,
        _date_bounds: Option<(Option<i64>, Option<i64>)>,
    ) -> query_read::Prefilter {
        let Some(entry) = self.entries.get(msg_idx) else {
            return query_read::Prefilter::Check;
        };
        if entry.safe_chars == 0 || entry.body_len == 0 {
            return query_read::Prefilter::Skip;
        }
        if let Some(wanted) = wanted_role
            && let Some(known) = tag_to_role(entry.role_tag)
            && known != wanted
        {
            return query_read::Prefilter::Skip;
        }
        query_read::Prefilter::Check
    }

    fn load_message(
        &mut self,
        msg_idx: usize,
        order: query_read::Order,
    ) -> Result<query_read::IndexedMessage<'_>, query_read::IndexedStoreError>
    {
        let entry = self
            .entries
            .get(msg_idx)
            .ok_or(query_read::IndexedStoreError::Corrupt)?;
        let role_tag = entry.role_tag;
        let det_flags = entry.det_flags;
        let safe_chars = entry.safe_chars as usize;
        let body_offset = entry.body_offset;
        let body_len = entry.body_len;
        let meta_len = entry.meta_len as usize;
        let all_safe_ascii = (det_flags & DETAILS_MSG_ALL_SAFE_ASCII) != 0;
        let has_checkpoints = (det_flags & DETAILS_MSG_HAS_CHECKPOINTS) != 0;
        let total_rec_len = meta_len.saturating_add(body_len as usize);

        if body_len as usize >= query_read::CHECKPOINT_MIN_BYTES
            || total_rec_len > DISK_SLIDING_MAX_RECORD_BYTES
            || has_checkpoints
        {
            let (role, checkpoints) = if meta_len == 0 {
                let role = tag_to_role(role_tag)
                    .ok_or(query_read::IndexedStoreError::Corrupt)?
                    .to_owned();
                if has_checkpoints {
                    return Err(query_read::IndexedStoreError::Corrupt);
                }
                (role, Vec::new())
            } else {
                self.reader.read_exact_into(
                    body_offset,
                    meta_len,
                    &mut self.meta_buf,
                )?;
                let mut raw = self.meta_buf.as_slice();
                let role = if let Some(known) = tag_to_role(role_tag) {
                    known.to_owned()
                } else {
                    read_str_prefixed_slice(&mut raw, 1024)
                        .ok_or(query_read::IndexedStoreError::Corrupt)?
                        .to_owned()
                };
                let checkpoints = if has_checkpoints {
                    let cp_count = usize::try_from(
                        read_u32_slice(&mut raw)
                            .ok_or(query_read::IndexedStoreError::Corrupt)?,
                    )
                    .map_err(|_| query_read::IndexedStoreError::Corrupt)?;
                    if cp_count.saturating_mul(4) > raw.len() {
                        return Err(query_read::IndexedStoreError::Corrupt);
                    }
                    let mut cps = Vec::with_capacity(cp_count);
                    let mut prev = 0u32;
                    for _ in 0..cp_count {
                        let cp = read_u32_slice(&mut raw)
                            .ok_or(query_read::IndexedStoreError::Corrupt)?;
                        if cp < prev || cp > body_len {
                            return Err(query_read::IndexedStoreError::Corrupt);
                        }
                        prev = cp;
                        cps.push(cp);
                    }
                    cps
                } else {
                    Vec::new()
                };
                if !raw.is_empty() {
                    return Err(query_read::IndexedStoreError::Corrupt);
                }
                (role, checkpoints)
            };
            return Ok(query_read::IndexedMessage::LargeDetails {
                role,
                byte_len: body_len,
                safe_chars,
                all_safe_ascii,
                checkpoints,
            });
        }

        let rec =
            self.reader
                .read_small_slice(body_offset, total_rec_len, order)?;
        let (mut meta_raw, body_raw) = rec
            .split_at_checked(meta_len)
            .ok_or(query_read::IndexedStoreError::Corrupt)?;
        let role = if let Some(known) = tag_to_role(role_tag) {
            known
        } else {
            read_str_prefixed_slice(&mut meta_raw, 1024)
                .ok_or(query_read::IndexedStoreError::Corrupt)?
        };
        if !meta_raw.is_empty() {
            return Err(query_read::IndexedStoreError::Corrupt);
        }
        let safe_body = std::str::from_utf8(body_raw)
            .map_err(|_| query_read::IndexedStoreError::Corrupt)?;
        Ok(query_read::IndexedMessage::SmallDetails {
            role,
            safe_body,
            safe_chars,
            all_safe_ascii,
        })
    }

    fn read_segment_bytes(
        &mut self,
        msg_idx: usize,
        seg_idx: usize,
        byte_start: u32,
        byte_len: u32,
        out: &mut Vec<u8>,
    ) -> Result<(), query_read::IndexedStoreError> {
        if seg_idx != 0 {
            return Err(query_read::IndexedStoreError::Corrupt);
        }
        let entry = self
            .entries
            .get(msg_idx)
            .ok_or(query_read::IndexedStoreError::Corrupt)?;
        if u64::from(byte_start).saturating_add(u64::from(byte_len))
            > u64::from(entry.body_len)
        {
            return Err(query_read::IndexedStoreError::Corrupt);
        }
        let start = entry
            .body_offset
            .saturating_add(u64::from(entry.meta_len))
            .saturating_add(u64::from(byte_start));
        self.reader.read_exact_into(start, byte_len as usize, out)
    }
}

#[allow(clippy::too_many_arguments)]
fn run_disk_page_with_store(
    header: &DiskCacheHeader,
    uri: &str,
    request: &query_read::Request,
    json: bool,
    zh: bool,
    store: &mut impl query_read::IndexedReadStore,
    out: &mut impl Write,
    warnings: &mut impl Write,
) -> Option<crate::Result<()>> {
    match query_read::page_indexed_store(
        uri,
        header.total_messages,
        &header.revision,
        request,
        zh,
        store,
    ) {
        Ok(page) => {
            let write_res = (|| -> crate::Result<()> {
                if !header.warnings.is_empty() {
                    warnings.write_all(&header.warnings)?;
                }
                super::read::write_page(&page, json, header.incomplete, zh, out)
            })();
            Some(write_res)
        }
        Err(query_read::IndexedPageError::Corrupt) => None,
        Err(query_read::IndexedPageError::Query(error)) => {
            if !header.warnings.is_empty() {
                let _ = warnings.write_all(&header.warnings);
            }
            Some(Err(error))
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn try_read_disk_page(
    dir: &Path,
    scheme: &str,
    source_root: &Path,
    id: &str,
    uri: &str,
    request: &query_read::Request,
    json: bool,
    zh: bool,
    out: &mut impl Write,
    warnings: &mut impl Write,
) -> Option<crate::Result<()>> {
    if query_read::request_is_details(request) == Some(true) {
        let det_path = disk_cache_file_path(
            dir,
            scheme,
            source_root,
            id,
            DISK_CACHE_SUFFIX_DETAILS,
        );
        if let Ok(mut file) = File::open(&det_path)
            && let Some((header, index_offset)) = read_and_validate_disk_header(
                &mut file,
                *DISK_CACHE_MAGIC_DETAILS,
                scheme,
                source_root,
                id,
                zh,
            )
            && let Some(mut store) = DiskDetailsStore::open(
                file,
                index_offset,
                header.total_messages,
                header.expected_file_len,
            )
            && let Some(result) = run_disk_page_with_store(
                &header, uri, request, json, zh, &mut store, out, warnings,
            )
        {
            return Some(result);
        }
        // Pure-text sessions without Reasoning/Plan/Tool parts have identical
        // visible and details bodies, so reuse the visible read cache.
        let vis_path = disk_cache_file_path(
            dir,
            scheme,
            source_root,
            id,
            DISK_CACHE_SUFFIX_READ,
        );
        let mut file = File::open(&vis_path).ok()?;
        let (header, index_offset) = read_and_validate_disk_header(
            &mut file,
            *DISK_CACHE_MAGIC_READ,
            scheme,
            source_root,
            id,
            zh,
        )?;
        if (header.extra_flags & HEADER_FLAG_NO_EXTRA_DETAILS) == 0 {
            return None;
        }
        let mut store = DiskVisibleStore::open(
            file,
            index_offset,
            header.total_messages,
            header.expected_file_len,
        )?;
        return run_disk_page_with_store(
            &header, uri, request, json, zh, &mut store, out, warnings,
        );
    }

    let path = disk_cache_file_path(
        dir,
        scheme,
        source_root,
        id,
        DISK_CACHE_SUFFIX_READ,
    );
    let mut file = File::open(&path).ok()?;
    let (header, index_offset) = read_and_validate_disk_header(
        &mut file,
        *DISK_CACHE_MAGIC_READ,
        scheme,
        source_root,
        id,
        zh,
    )?;
    let mut store = DiskVisibleStore::open(
        file,
        index_offset,
        header.total_messages,
        header.expected_file_len,
    )?;
    run_disk_page_with_store(
        &header, uri, request, json, zh, &mut store, out, warnings,
    )
}

#[allow(clippy::too_many_arguments)]
fn window_and_write_disk_ctx_cache(
    dir: &Path,
    scheme: &str,
    source_root: &Path,
    id: &str,
    locator: &str,
    before: usize,
    after: usize,
    incomplete: bool,
    zh: bool,
    warnings: &[u8],
    sources: &[SourceStat],
    data: &SessionData,
    fallback_revision: impl FnOnce(&SessionData) -> crate::Result<(String, usize)>,
) -> crate::Result<Range<usize>> {
    if !locator.contains(':') {
        return Err(t("MESSAGE_LOCATOR_INVALID", zh, &[]).into());
    }
    if sources.is_empty()
        || data.messages.is_empty()
        || !can_write_disk_cache(dir)
    {
        let (revision, _) = fallback_revision(data)?;
        return context::window_with_revision(
            data, &revision, locator, before, after, zh,
        );
    }
    let Some((tmp_path, mut file)) = create_private_temp_file(dir) else {
        let (revision, _) = fallback_revision(data)?;
        return context::window_with_revision(
            data, &revision, locator, before, after, zh,
        );
    };

    let revision_placeholder = "0".repeat(64);
    let mut header_buf = Vec::with_capacity(512);
    let init_ok = write_disk_header(
        &mut header_buf,
        &DiskHeaderWrite {
            magic: *DISK_CACHE_MAGIC_CTX,
            scheme,
            source_root,
            id,
            revision: &revision_placeholder,
            incomplete,
            zh,
            extra_flags: 0,
            warnings,
            sources,
            total_messages: data.messages.len(),
            expected_file_len: 0,
        },
    )
    .is_ok();
    let index_offset = header_buf.len() as u64;
    let index_size = data.messages.len() * CTX_INDEX_ENTRY_BYTES;
    let mut index_buf = vec![0u8; index_size];
    let mut payload_pos = index_offset + index_size as u64;
    let mut write_aborted = !init_ok
        || payload_pos > DISK_CACHE_MAX_BYTES
        || file.write_all(&header_buf).is_err()
        || file.write_all(&index_buf).is_err();

    let mut writer = BufWriter::with_capacity(64 * 1024, &mut file);
    let mut msg_idx = 0usize;
    let rev_res = context::revision_with_message_json(data, |msg_bytes| {
        let idx = msg_idx;
        msg_idx += 1;
        if !write_aborted {
            let next_pos = payload_pos.saturating_add(msg_bytes.len() as u64);
            if next_pos > DISK_CACHE_MAX_BYTES {
                write_aborted = true;
            } else if let Ok(len) = u32::try_from(msg_bytes.len())
                && writer.write_all(msg_bytes).is_ok()
            {
                let slot = &mut index_buf[idx * CTX_INDEX_ENTRY_BYTES
                    ..(idx + 1) * CTX_INDEX_ENTRY_BYTES];
                slot[0..8].copy_from_slice(&payload_pos.to_le_bytes());
                slot[8..12].copy_from_slice(&len.to_le_bytes());
                payload_pos = next_pos;
            } else {
                write_aborted = true;
            }
        }
        Ok(())
    });
    let flush_ok = !write_aborted && writer.flush().is_ok();
    drop(writer);

    let (revision, _) = match rev_res {
        Ok(pair) => pair,
        Err(error) => {
            drop(file);
            let _ = std::fs::remove_file(&tmp_path);
            return Err(error);
        }
    };
    let range = match context::window_with_revision(
        data, &revision, locator, before, after, zh,
    ) {
        Ok(range) => range,
        Err(error) => {
            drop(file);
            let _ = std::fs::remove_file(&tmp_path);
            return Err(error);
        }
    };

    let finalized =
        flush_ok && revision.len() == revision_placeholder.len() && {
            header_buf.clear();
            write_disk_header(
                &mut header_buf,
                &DiskHeaderWrite {
                    magic: *DISK_CACHE_MAGIC_CTX,
                    scheme,
                    source_root,
                    id,
                    revision: &revision,
                    incomplete,
                    zh,
                    extra_flags: 0,
                    warnings,
                    sources,
                    total_messages: data.messages.len(),
                    expected_file_len: payload_pos,
                },
            )
            .is_ok()
                && header_buf.len() as u64 == index_offset
                && file.seek(SeekFrom::Start(0)).is_ok()
                && file.write_all(&header_buf).is_ok()
                && file.write_all(&index_buf).is_ok()
                && file.flush().is_ok()
        };
    drop(file);
    if finalized && payload_pos <= DISK_CACHE_MAX_BYTES {
        let final_path = disk_cache_file_path(
            dir,
            scheme,
            source_root,
            id,
            DISK_CACHE_SUFFIX_CTX,
        );
        if std::fs::rename(&tmp_path, &final_path).is_ok() {
            prune_disk_cache_dir(dir, &final_path);
        } else {
            let _ = std::fs::remove_file(&tmp_path);
        }
    } else {
        let _ = std::fs::remove_file(&tmp_path);
    }
    Ok(range)
}

#[allow(clippy::too_many_arguments)]
fn try_read_disk_context(
    dir: &Path,
    scheme: &str,
    source_root: &Path,
    id: &str,
    operation: &UriOperation,
    locator: &str,
    zh: bool,
    out: &mut impl Write,
    warnings: &mut impl Write,
) -> Option<crate::Result<()>> {
    let path = disk_cache_file_path(
        dir,
        scheme,
        source_root,
        id,
        DISK_CACHE_SUFFIX_CTX,
    );
    let mut file = File::open(&path).ok()?;
    let (header, index_offset) = read_and_validate_disk_header(
        &mut file,
        *DISK_CACHE_MAGIC_CTX,
        scheme,
        source_root,
        id,
        zh,
    )?;
    let file_len = header.expected_file_len;
    let index_end = index_offset
        .checked_add((header.total_messages * CTX_INDEX_ENTRY_BYTES) as u64)?;
    if index_end > file_len {
        return None;
    }
    let range = match context::window_with_revision_len(
        header.total_messages,
        &header.revision,
        locator,
        operation.before,
        operation.after,
        zh,
    ) {
        Ok(range) => range,
        Err(error) => {
            if !header.warnings.is_empty() {
                let _ = warnings.write_all(&header.warnings);
            }
            return Some(Err(error));
        }
    };
    let window_index_pos =
        index_offset + (range.start * CTX_INDEX_ENTRY_BYTES) as u64;
    let mut window_index = vec![0u8; range.len() * CTX_INDEX_ENTRY_BYTES];
    file.seek(SeekFrom::Start(window_index_pos)).ok()?;
    file.read_exact(&mut window_index).ok()?;

    if operation.json {
        let mut raw_messages = Vec::with_capacity(range.len());
        for (i, entry) in
            window_index.chunks_exact(CTX_INDEX_ENTRY_BYTES).enumerate()
        {
            let msg_idx = range.start + i;
            let offset = u64::from_le_bytes(entry[0..8].try_into().unwrap());
            let len = u32::from_le_bytes(entry[8..12].try_into().unwrap());
            if offset < index_end
                || offset.checked_add(u64::from(len))? > file_len
            {
                return None;
            }
            file.seek(SeekFrom::Start(offset)).ok()?;
            let mut buf = vec![0u8; len as usize];
            file.read_exact(&mut buf).ok()?;
            serde_json::from_slice::<serde::de::IgnoredAny>(&buf).ok()?;
            raw_messages.push((msg_idx + 1, buf));
        }
        let write_res = (|| -> crate::Result<()> {
            if !header.warnings.is_empty() {
                warnings.write_all(&header.warnings)?;
            }
            out.write_all(
                br#"{"schema_version":1,"kind":"context","status":"#,
            )?;
            out.write_all(if header.incomplete {
                br#""partial""#
            } else {
                br#""ok""#
            })?;
            out.write_all(br#","data":{"uri":"#)?;
            serde_json::to_writer(&mut *out, &operation.uri)?;
            out.write_all(br#","locator":"#)?;
            serde_json::to_writer(&mut *out, locator)?;
            write!(
                out,
                r#","total_messages":{},"start":{},"end":{},"messages":["#,
                header.total_messages,
                range.start + 1,
                range.end
            )?;
            for (idx, (position, raw_json)) in raw_messages.iter().enumerate() {
                if idx > 0 {
                    out.write_all(b",")?;
                }
                write!(out, r#"{{"position":{position},"message":"#)?;
                out.write_all(raw_json)?;
                out.write_all(b"}")?;
            }
            out.write_all(b"]}}\n")?;
            Ok(())
        })();
        return Some(write_res);
    }

    let mut parsed_messages: Vec<(usize, String, String)> =
        Vec::with_capacity(range.len());
    let mut raw_buf = Vec::new();
    for (i, entry) in
        window_index.chunks_exact(CTX_INDEX_ENTRY_BYTES).enumerate()
    {
        let msg_idx = range.start + i;
        let offset = u64::from_le_bytes(entry[0..8].try_into().unwrap());
        let len = u32::from_le_bytes(entry[8..12].try_into().unwrap());
        if offset < index_end || offset.checked_add(u64::from(len))? > file_len
        {
            return None;
        }
        file.seek(SeekFrom::Start(offset)).ok()?;
        raw_buf.resize(len as usize, 0);
        file.read_exact(&mut raw_buf).ok()?;
        let (role, searchable) = transcript::cached_context_message(&raw_buf)?;
        parsed_messages.push((msg_idx + 1, role, searchable));
    }
    let write_res = (|| -> crate::Result<()> {
        if !header.warnings.is_empty() {
            warnings.write_all(&header.warnings)?;
        }
        writeln!(
            out,
            "{}",
            t(
                "MESSAGE_CONTEXT_RANGE",
                zh,
                &[
                    ("start", (range.start + 1).to_string()),
                    ("end", range.end.to_string()),
                    ("total", header.total_messages.to_string())
                ]
            )
        )?;
        let entries: Vec<(usize, &str, &str)> = parsed_messages
            .iter()
            .map(|(pos, role, body)| (*pos, role.as_str(), body.as_str()))
            .collect();
        writeln!(out, "{}", render::context_entries(&operation.uri, &entries))?;
        Ok(())
    })();
    Some(write_res)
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

pub fn run_classified_with_cache_vec(
    operation: &UriOperation,
    cache: &mut SessionCache,
    zh: bool,
    warnings: &mut impl Write,
) -> crate::Result<(RunOutcome, Vec<u8>)> {
    let mut buffer = Vec::new();
    let outcome = run_inner(operation, Some(cache), zh, &mut buffer, warnings)?;
    if matches!(outcome, RunOutcome::Succeeded) {
        Ok((outcome, buffer))
    } else {
        warnings.write_all(&buffer)?;
        Ok((outcome, Vec::new()))
    }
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
    let disk_cache = cache.is_none().then(disk_cache_dir).flatten();
    run_for_target(
        operation,
        ResolvedTarget {
            info: &registration.info,
            id,
            open: registration.open,
            revision: context::revision_and_bytes,
        },
        cache,
        disk_cache.as_deref(),
        zh,
        out,
        warnings,
    )
}

fn run_for_target<O, R>(
    operation: &UriOperation,
    target: ResolvedTarget<'_, O, R>,
    mut cache: Option<&mut SessionCache>,
    disk_cache: Option<&Path>,
    zh: bool,
    out: &mut impl Write,
    warnings: &mut impl Write,
) -> crate::Result<RunOutcome>
where
    O: FnOnce() -> Box<dyn Provider>,
    R: FnOnce(&SessionData) -> crate::Result<(String, usize)>,
{
    let is_page = matches!(&operation.read, Some(ReadOperation::Page(_)));
    let is_context_print = !operation.head
        && operation.read.is_none()
        && operation.message.is_some()
        && operation.formats.contains(&OutputFormat::Print)
        && operation.formats.iter().all(|f| *f == OutputFormat::Print);

    if operation.head
        && let Some(cache_ref) = cache.as_deref_mut()
    {
        if let Some(cached) =
            cache_ref.get_head(target.info.scheme, target.id, zh)
        {
            if !cached.warnings.is_empty() {
                warnings.write_all(&cached.warnings)?;
            }
            return Ok(
                if head(
                    operation,
                    target.info,
                    &cached.session,
                    cached.incomplete,
                    zh,
                    out,
                )? {
                    RunOutcome::Succeeded
                } else {
                    RunOutcome::Failed
                },
            );
        }
        if cache_ref.get_miss(target.info.scheme, target.id) {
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
            return Ok(RunOutcome::SessionNotFound);
        }
    }

    if (is_page || is_context_print)
        && let Some(cached) = cache
            .as_deref_mut()
            .and_then(|c| c.get(target.info.scheme, target.id, zh))
    {
        if !cached.warnings.is_empty() {
            warnings.write_all(&cached.warnings)?;
        }
        if let Some(ReadOperation::Page(request)) = &operation.read {
            let uri = format!("{}://{}", target.info.scheme, target.id);
            let mut read_cache = cached.read_cache.lock().unwrap();
            let page = query_read::page_with_cache(
                &uri,
                &cached.data,
                &cached.revision,
                request,
                &mut read_cache,
                zh,
            )?;
            drop(read_cache);
            super::read::write_page(
                &page,
                operation.json,
                cached.incomplete,
                zh,
                out,
            )?;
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
                    cached.incomplete,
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

    let mut provider = (target.open)();
    let source_root = if let (None, Some(_)) = (&cache, disk_cache)
        && (is_page || is_context_print)
    {
        provider
            .select_source()
            .ok()
            .flatten()
            .map(Path::to_path_buf)
    } else {
        None
    };

    if let (Some(cache_dir), Some(root)) = (disk_cache, source_root.as_deref())
    {
        if let Some(ReadOperation::Page(request)) = &operation.read {
            let uri = format!("{}://{}", target.info.scheme, target.id);
            if let Some(result) = try_read_disk_page(
                cache_dir,
                target.info.scheme,
                root,
                target.id,
                &uri,
                request,
                operation.json,
                zh,
                out,
                warnings,
            ) {
                result?;
                return Ok(RunOutcome::Succeeded);
            }
        } else if is_context_print
            && let Some(locator) = &operation.message
            && let Some(result) = try_read_disk_context(
                cache_dir,
                target.info.scheme,
                root,
                target.id,
                operation,
                locator,
                zh,
                out,
                warnings,
            )
        {
            result?;
            return Ok(RunOutcome::Succeeded);
        }
    }

    let mut incomplete = false;
    let mut lookup_failed = false;
    let mut warning_capture = WarningCapture::new(warnings);
    let Some(session) = find_with_provider(
        target.info,
        provider.as_mut(),
        target.id,
        &mut incomplete,
        &mut lookup_failed,
        zh,
        &mut warning_capture,
    )?
    else {
        if let Some(cache_ref) = cache {
            cache_ref.evict(target.info.scheme, target.id);
            cache_ref.evict_head(target.info.scheme, target.id);
            if operation.head
                && !lookup_failed
                && warning_capture.captured.is_empty()
                && let Some(snapshot) = snapshot_provider_tree(
                    target.info.scheme,
                    provider.as_mut(),
                )
            {
                cache_ref.insert_miss(target.info.scheme, target.id, snapshot);
            }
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

    if let Some(cache_ref) = cache.as_deref_mut() {
        let head_sources = snapshot_sources(provider.change_sources(&session));
        cache_ref.insert_head(
            target.info.scheme,
            target.id,
            CachedHead {
                sources: head_sources,
                session: session.clone(),
                incomplete,
                warnings: warning_capture.captured.clone(),
                zh,
            },
        );
    }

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
        let sources = (cache.is_some() || disk_cache.is_some())
            .then(|| snapshot_sources(provider.change_sources(&session)));
        let data = Arc::new(read(
            provider.as_ref(),
            &session,
            &mut incomplete,
            zh,
            &mut warning_capture,
        )?);
        let (revision, bytes) = (target.revision)(&data)?;
        let captured_warnings = warning_capture.captured;
        let uri = format!("{}://{}", target.info.scheme, target.id);
        let page = if let (Some(cache_ref), Some(sources)) =
            (cache, sources.as_ref())
        {
            let inserted = cache_ref.insert(
                target.info.scheme,
                target.id,
                CacheInsert {
                    sources: sources.clone(),
                    data: Arc::clone(&data),
                    revision: revision.clone(),
                    bytes,
                    incomplete,
                    warnings: captured_warnings,
                    zh,
                },
            );
            if let Some(cached) = inserted {
                let mut read_cache = cached.read_cache.lock().unwrap();
                query_read::page_with_cache(
                    &uri,
                    &cached.data,
                    &cached.revision,
                    request,
                    &mut read_cache,
                    zh,
                )?
            } else {
                query_read::page_with_revision(
                    &uri, &data, &revision, request, zh,
                )?
            }
        } else {
            let page = query_read::page_with_revision(
                &uri, &data, &revision, request, zh,
            )?;
            if let (Some(cache_dir), Some(root), Some(sources)) =
                (disk_cache, source_root.as_deref(), sources.as_deref())
                && !data.messages.is_empty()
                && (page.next_cursor.is_some()
                    || bytes >= DISK_CACHE_MIN_PERSIST_BYTES)
            {
                let has_extra = session_has_extra_details(&data);
                if page.options.details && has_extra {
                    write_disk_details_cache(
                        cache_dir,
                        target.info.scheme,
                        root,
                        target.id,
                        &revision,
                        incomplete,
                        zh,
                        &captured_warnings,
                        sources,
                        &data,
                    );
                } else {
                    write_disk_read_cache(
                        cache_dir,
                        target.info.scheme,
                        root,
                        target.id,
                        &revision,
                        incomplete,
                        zh,
                        &captured_warnings,
                        sources,
                        &data,
                        !has_extra,
                    );
                }
            }
            page
        };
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
                &mut warning_capture,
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
    let sources = (is_context_print
        && (cache.is_some() || disk_cache.is_some()))
    .then(|| snapshot_sources(provider.change_sources(&session)));
    let data = Arc::new(read(
        provider.as_ref(),
        &session,
        &mut incomplete,
        zh,
        &mut warning_capture,
    )?);
    let captured_warnings = warning_capture.captured;
    let range = if let (Some(cache_ref), Some(sources)) =
        (cache, sources.as_ref())
    {
        let (revision, bytes) = (target.revision)(&data)?;
        let _ = cache_ref.insert(
            target.info.scheme,
            target.id,
            CacheInsert {
                sources: sources.clone(),
                data: Arc::clone(&data),
                revision: revision.clone(),
                bytes,
                incomplete,
                warnings: captured_warnings,
                zh,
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
    } else if is_context_print
        && let (Some(cache_dir), Some(root), Some(sources)) =
            (disk_cache, source_root.as_deref(), sources.as_deref())
    {
        window_and_write_disk_ctx_cache(
            cache_dir,
            target.info.scheme,
            root,
            target.id,
            locator,
            operation.before,
            operation.after,
            incomplete,
            zh,
            &captured_warnings,
            sources,
            &data,
            target.revision,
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
        if export_excerpt(
            &excerpt,
            &operation.formats,
            &output,
            operation.open,
            zh,
            out,
            warnings,
        )? {
            RunOutcome::Succeeded
        } else {
            RunOutcome::Failed
        },
    )
}

fn find_with_provider(
    info: &ProviderInfo,
    provider: &mut dyn Provider,
    id: &str,
    incomplete: &mut bool,
    lookup_failed: &mut bool,
    zh: bool,
    warnings: &mut impl Write,
) -> crate::Result<Option<Session>> {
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
            Ok(lookup.session)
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
        let messages: Vec<_> = range
            .clone()
            .map(|index| ContextMessage {
                position: index + 1,
                message: &data.messages[index],
            })
            .collect();
        serde_json::to_writer(
            &mut *out,
            &ContextEnvelope {
                schema_version: 1,
                kind: "context",
                status: if incomplete { "partial" } else { "ok" },
                data: ContextData {
                    uri,
                    locator,
                    total_messages: data.messages.len(),
                    start: range.start + 1,
                    end: range.end,
                    messages,
                },
            },
        )?;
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
        writeln!(out, "{}", render::context(uri, data, range))?;
    }
    Ok(true)
}

fn export_excerpt(
    excerpt: &export::Excerpt<'_>,
    formats: &[OutputFormat],
    output: &Path,
    open: bool,
    zh: bool,
    out: &mut impl Write,
    warnings: &mut impl Write,
) -> crate::Result<bool> {
    let mut html_path = None;
    for format in formats {
        let path = excerpt.write(*format, output)?;
        writeln!(
            out,
            "{}",
            terminal(
                "MESSAGE_CONTEXT_EXPORTED",
                zh,
                &[("format", format.name().into()), ("path", path_text(&path))]
            )
        )?;
        if *format == OutputFormat::Html && html_path.is_none() {
            html_path = Some(path);
        }
    }
    if let Some(path) = html_path {
        maybe_open_html(open, &path, zh, warnings)?;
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
                render::write_transcript(out, uri, data)?;
                out.write_all(b"\n")?;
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
            Ok(path) => {
                exported(*format, &path, summary.is_some(), zh, out)?;
                if *format == OutputFormat::Html {
                    maybe_open_html(operation.open, &path, zh, warnings)?;
                }
                success = true;
            }
            Err(error) => write!(out, "{}", read_failed(error.as_ref()))?,
        }
    }
    Ok(success)
}

fn maybe_open_html(
    open: bool,
    path: &Path,
    zh: bool,
    warnings: &mut impl Write,
) -> crate::Result<()> {
    if !open {
        return Ok(());
    }
    if let Err(error) = crate::terminal::browser::open_file(path) {
        writeln!(
            warnings,
            "{}",
            terminal(
                "OPEN_BROWSER_FAILED",
                zh,
                &[("path", path_text(path)), ("error", error)]
            )
        )?;
    }
    Ok(())
}

fn exported(
    format: OutputFormat,
    path: &Path,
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
    writeln!(
        out,
        "{}",
        if zh {
            format!("✅ 已导出 [{format}] 到: {path}")
        } else {
            format!("✅ Exported session [{format}] to: {path}")
        }
    )?;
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
    use agent_dump_core::session::Stats;
    use agent_dump_core::session::timestamp::Timestamp;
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
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                let _ = std::fs::set_permissions(
                    &self.0,
                    std::fs::Permissions::from_mode(0o700),
                );
            }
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
        attach_tool: bool,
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
                attach_tool: false,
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
                    let mut parts = vec![Part::text(line.into(), ts)];
                    if self.0.attach_tool && role == "assistant" {
                        parts.push(Part::tool(
                            "bash",
                            &format!("call-{}", index + 1),
                            serde_json::json!({
                                "input": {"cmd": "echo hi"},
                                "output": format!("工具结果-{}-{}", index + 1, "x中文".repeat(2000))
                            }),
                            ts,
                        ));
                    }
                    Message::new(format!("m{}", index + 1), role, ts, parts)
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

    fn head_op(id: &str) -> UriOperation {
        UriOperation {
            uri: format!("test://{id}"),
            head: true,
            summary: false,
            message: None,
            before: 3,
            after: 3,
            json: true,
            read: None,
            formats: Vec::new(),
            output: None,
            export: export::ExportOptions::default(),
            open: false,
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
            open: false,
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
            open: false,
        }
    }

    fn exec_mock_with_disk(
        op: &UriOperation,
        id: &str,
        state: &MockState,
        revision_calls: &Arc<AtomicUsize>,
        cache: Option<&mut SessionCache>,
        disk_cache: Option<&Path>,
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
                    context::revision_and_bytes(data)
                },
            },
            cache,
            disk_cache,
            false,
            &mut out,
            &mut warnings,
        )?;
        Ok((outcome, out, warnings))
    }

    fn exec_mock(
        op: &UriOperation,
        id: &str,
        state: &MockState,
        revision_calls: &Arc<AtomicUsize>,
        cache: Option<&mut SessionCache>,
    ) -> crate::Result<(RunOutcome, Vec<u8>, Vec<u8>)> {
        exec_mock_with_disk(op, id, state, revision_calls, cache, None)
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
    fn caches_and_replays_warnings_while_skipping_empty_change_sources() {
        let dir = TestDir::new();
        let path = dir.path().join("s1");
        std::fs::write(&path, "hello\nworld\n").unwrap();

        let start = page_op(
            "s1",
            query_read::Request::Start(query_read::Options::default()),
        );

        // 1. Empty change_sources still never caches.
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

        // 2. Warning during find is cached and replayed identically on hit.
        let mut warn_find = MockState::new(dir.path().to_path_buf());
        warn_find.warn_on_find = true;
        let rev_calls = Arc::new(AtomicUsize::new(0));
        let mut cache = SessionCache::default();
        let (_, out1, w1) =
            exec_mock(&start, "s1", &warn_find, &rev_calls, Some(&mut cache))
                .unwrap();
        let (_, out2, w2) =
            exec_mock(&start, "s1", &warn_find, &rev_calls, Some(&mut cache))
                .unwrap();
        assert!(!w1.is_empty());
        assert_eq!(w1, w2);
        assert_eq!(out1, out2);
        assert_eq!(
            serde_json::from_slice::<serde_json::Value>(&out2).unwrap()["status"],
            "partial"
        );
        assert_eq!(warn_find.find_calls.load(Ordering::SeqCst), 1);
        assert_eq!(warn_find.read_calls.load(Ordering::SeqCst), 1);

        // 3. Warning during read is cached, replayed, and invalidated on edit.
        let mut warn_read = MockState::new(dir.path().to_path_buf());
        warn_read.warn_on_read = true;
        let rev_calls = Arc::new(AtomicUsize::new(0));
        let mut cache = SessionCache::default();
        let (_, out1, w1) =
            exec_mock(&start, "s1", &warn_read, &rev_calls, Some(&mut cache))
                .unwrap();
        let (_, out2, w2) =
            exec_mock(&start, "s1", &warn_read, &rev_calls, Some(&mut cache))
                .unwrap();
        assert!(!w1.is_empty());
        assert_eq!(w1, w2);
        assert_eq!(out1, out2);
        assert_eq!(warn_read.read_calls.load(Ordering::SeqCst), 1);

        // Editing the file invalidates the warning entry cleanly.
        warn_read.warn_on_read = false;
        std::fs::write(&path, "hello\nworld\nfixed\n").unwrap();
        let (_, out3, w3) =
            exec_mock(&start, "s1", &warn_read, &rev_calls, Some(&mut cache))
                .unwrap();
        assert!(w3.is_empty());
        assert_eq!(
            serde_json::from_slice::<serde_json::Value>(&out3).unwrap()["status"],
            "ok"
        );
        assert_eq!(warn_read.read_calls.load(Ordering::SeqCst), 2);
    }

    #[test]
    fn enforces_lru_entry_limit_byte_budget_and_single_oversized_slot() {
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

        exec_mock(&op_a, "a", &state, &rev_calls, Some(&mut cache)).unwrap();
        exec_mock(&op_b, "b", &state, &rev_calls, Some(&mut cache)).unwrap();
        exec_mock(&op_a, "a", &state, &rev_calls, Some(&mut cache)).unwrap();
        assert_eq!(state.find_calls.load(Ordering::SeqCst), 2);
        exec_mock(&op_c, "c", &state, &rev_calls, Some(&mut cache)).unwrap();
        assert_eq!(state.find_calls.load(Ordering::SeqCst), 3);
        exec_mock(&op_a, "a", &state, &rev_calls, Some(&mut cache)).unwrap();
        assert_eq!(state.find_calls.load(Ordering::SeqCst), 3);
        exec_mock(&op_b, "b", &state, &rev_calls, Some(&mut cache)).unwrap();
        assert_eq!(state.find_calls.load(Ordering::SeqCst), 4);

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
        exec_mock(
            &op_b,
            "b",
            &state_budget,
            &rev_budget,
            Some(&mut budget_cache),
        )
        .unwrap();
        assert_eq!(state_budget.find_calls.load(Ordering::SeqCst), 2);
        exec_mock(
            &op_a,
            "a",
            &state_budget,
            &rev_budget,
            Some(&mut budget_cache),
        )
        .unwrap();
        assert_eq!(state_budget.find_calls.load(Ordering::SeqCst), 3);

        // 3. Oversized entry retains a single active slot and evicts others.
        let state_over = MockState::new(dir.path().to_path_buf());
        let rev_over = Arc::new(AtomicUsize::new(0));
        let mut tiny_cache = SessionCache::new(32, single_bytes - 1);
        exec_mock(&op_a, "a", &state_over, &rev_over, Some(&mut tiny_cache))
            .unwrap();
        assert_eq!(tiny_cache.entries.len(), 1);
        // Repeated pagination hits the retained oversized slot.
        exec_mock(&op_a, "a", &state_over, &rev_over, Some(&mut tiny_cache))
            .unwrap();
        assert_eq!(state_over.find_calls.load(Ordering::SeqCst), 1);
        // Loading another oversized session replaces the single slot cleanly.
        exec_mock(&op_b, "b", &state_over, &rev_over, Some(&mut tiny_cache))
            .unwrap();
        assert_eq!(tiny_cache.entries.len(), 1);
        assert_eq!(tiny_cache.entries[0].0.1, "b");
        assert_eq!(state_over.find_calls.load(Ordering::SeqCst), 2);
    }

    #[test]
    fn head_cache_hits_and_invalidates_on_edit_and_creation() {
        let dir = TestDir::new();
        let path = dir.path().join("s1");
        std::fs::write(&path, "one\ntwo\n").unwrap();

        let state = MockState::new(dir.path().to_path_buf());
        let rev_calls = Arc::new(AtomicUsize::new(0));
        let mut cache = SessionCache::default();

        // Hit on existing session
        let op = head_op("s1");
        let (_, out1, _) =
            exec_mock(&op, "s1", &state, &rev_calls, Some(&mut cache)).unwrap();
        let (_, out2, _) =
            exec_mock(&op, "s1", &state, &rev_calls, Some(&mut cache)).unwrap();
        assert_eq!(out1, out2);
        assert_eq!(state.find_calls.load(Ordering::SeqCst), 1);

        // Edit invalidates head cache immediately
        std::fs::write(&path, "one\ntwo\nthree\n").unwrap();
        exec_mock(&op, "s1", &state, &rev_calls, Some(&mut cache)).unwrap();
        assert_eq!(state.find_calls.load(Ordering::SeqCst), 2);

        // Negative miss caches while tree is unchanged, invalidates on create
        let missing_op = head_op("missing");
        let (o1, _, _) = exec_mock(
            &missing_op,
            "missing",
            &state,
            &rev_calls,
            Some(&mut cache),
        )
        .unwrap();
        assert!(matches!(o1, RunOutcome::SessionNotFound));
        assert_eq!(state.find_calls.load(Ordering::SeqCst), 3);

        let (o2, _, _) = exec_mock(
            &missing_op,
            "missing",
            &state,
            &rev_calls,
            Some(&mut cache),
        )
        .unwrap();
        assert!(matches!(o2, RunOutcome::SessionNotFound));
        assert_eq!(state.find_calls.load(Ordering::SeqCst), 3);

        std::fs::write(dir.path().join("missing"), "appeared\n").unwrap();
        let (o3, _, _) = exec_mock(
            &missing_op,
            "missing",
            &state,
            &rev_calls,
            Some(&mut cache),
        )
        .unwrap();
        assert!(matches!(o3, RunOutcome::Succeeded));
        assert_eq!(state.find_calls.load(Ordering::SeqCst), 4);
    }

    #[test]
    fn cli_disk_read_cache_hits_invalidates_and_falls_back_when_readonly() {
        let dir = TestDir::new();
        let cache_dir = TestDir::new();
        let session_path = dir.path().join("s1");
        std::fs::write(&session_path, "one\ntwo\nthree\nfour\n").unwrap();

        let state = MockState::new(dir.path().to_path_buf());
        let rev_calls = Arc::new(AtomicUsize::new(0));
        let start = page_op(
            "s1",
            query_read::Request::Start(query_read::Options {
                limit: 1,
                order: query_read::Order::Asc,
                ..query_read::Options::default()
            }),
        );

        // Page 1 populates disk cache.
        let (o1, out1, _) = exec_mock_with_disk(
            &start,
            "s1",
            &state,
            &rev_calls,
            None,
            Some(cache_dir.path()),
        )
        .unwrap();
        assert!(matches!(o1, RunOutcome::Succeeded));
        assert_eq!(state.read_calls.load(Ordering::SeqCst), 1);
        let page1: serde_json::Value = serde_json::from_slice(&out1).unwrap();
        let cursor1 = page1["data"]["next_cursor"].as_str().unwrap().to_owned();
        let locator2 =
            format!("{}:2", page1["data"]["revision"].as_str().unwrap());

        // Page 2 hits disk cache without calling find/read/revision.
        let cont1 = page_op("s1", query_read::Request::Continue(cursor1));
        let (o2, out2, _) = exec_mock_with_disk(
            &cont1,
            "s1",
            &state,
            &rev_calls,
            None,
            Some(cache_dir.path()),
        )
        .unwrap();
        assert!(matches!(o2, RunOutcome::Succeeded));
        assert_eq!(state.find_calls.load(Ordering::SeqCst), 1);
        assert_eq!(state.read_calls.load(Ordering::SeqCst), 1);
        assert_eq!(rev_calls.load(Ordering::SeqCst), 1);

        // Parity with direct execution.
        let direct_state = MockState::new(dir.path().to_path_buf());
        let direct_rev = Arc::new(AtomicUsize::new(0));
        let (_, direct_out2, _) =
            exec_mock(&cont1, "s1", &direct_state, &direct_rev, None).unwrap();
        assert_eq!(out2, direct_out2);

        // Context disk cache hit + parity.
        let ctx_op = context_op("s1", &locator2, 1, 1);
        let (_, ctx1, _) = exec_mock_with_disk(
            &ctx_op,
            "s1",
            &state,
            &rev_calls,
            None,
            Some(cache_dir.path()),
        )
        .unwrap();
        assert_eq!(state.read_calls.load(Ordering::SeqCst), 2);
        let (_, ctx2, _) = exec_mock_with_disk(
            &ctx_op,
            "s1",
            &state,
            &rev_calls,
            None,
            Some(cache_dir.path()),
        )
        .unwrap();
        assert_eq!(state.read_calls.load(Ordering::SeqCst), 2);
        assert_eq!(ctx1, ctx2);

        // Editing source file invalidates disk cache and rejects stale cursor.
        std::fs::write(&session_path, "one\ntwo\nthree\nfour\nfive\n").unwrap();
        let stale = exec_mock_with_disk(
            &cont1,
            "s1",
            &state,
            &rev_calls,
            None,
            Some(cache_dir.path()),
        )
        .err()
        .unwrap();
        assert_eq!(stale.to_string(), t("READ_CURSOR_STALE", false, &[]));
        assert_eq!(state.read_calls.load(Ordering::SeqCst), 3);

        // Read-only cache directory degrades silently without error.
        let ro_dir = TestDir::new();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(
                ro_dir.path(),
                std::fs::Permissions::from_mode(0o500),
            )
            .unwrap();
        }
        let (ro_outcome, ro_out, ro_warn) = exec_mock_with_disk(
            &start,
            "s1",
            &state,
            &rev_calls,
            None,
            Some(ro_dir.path()),
        )
        .unwrap();
        assert!(matches!(ro_outcome, RunOutcome::Succeeded));
        assert!(ro_warn.is_empty());
        assert!(!ro_out.is_empty());
    }

    #[test]
    fn text_mode_context_uses_and_shares_disk_ctx_cache_with_parity() {
        let dir = TestDir::new();
        let cache_dir = TestDir::new();
        let session_path = dir.path().join("s1");
        std::fs::write(&session_path, "first\nsecond 中文\nthird\nfourth\n")
            .unwrap();

        let state = MockState::new(dir.path().to_path_buf());
        let rev_calls = Arc::new(AtomicUsize::new(0));
        let start = page_op(
            "s1",
            query_read::Request::Start(query_read::Options::default()),
        );
        let (_, page_out, _) =
            exec_mock(&start, "s1", &state, &rev_calls, None).unwrap();
        let page_val: serde_json::Value =
            serde_json::from_slice(&page_out).unwrap();
        let locator =
            format!("{}:2", page_val["data"]["revision"].as_str().unwrap());

        let mut text_ctx = context_op("s1", &locator, 1, 1);
        text_ctx.json = false;
        let json_ctx = context_op("s1", &locator, 1, 1);

        let direct_state = MockState::new(dir.path().to_path_buf());
        let direct_rev = Arc::new(AtomicUsize::new(0));
        let (_, direct_text, _) =
            exec_mock(&text_ctx, "s1", &direct_state, &direct_rev, None)
                .unwrap();
        let (_, direct_json, _) =
            exec_mock(&json_ctx, "s1", &direct_state, &direct_rev, None)
                .unwrap();

        let disk_state = MockState::new(dir.path().to_path_buf());
        let disk_rev = Arc::new(AtomicUsize::new(0));
        let (_, cold_text, _) = exec_mock_with_disk(
            &text_ctx,
            "s1",
            &disk_state,
            &disk_rev,
            None,
            Some(cache_dir.path()),
        )
        .unwrap();
        assert_eq!(cold_text, direct_text);
        assert_eq!(disk_state.read_calls.load(Ordering::SeqCst), 1);

        let (_, hot_text, _) = exec_mock_with_disk(
            &text_ctx,
            "s1",
            &disk_state,
            &disk_rev,
            None,
            Some(cache_dir.path()),
        )
        .unwrap();
        let (_, hot_json, _) = exec_mock_with_disk(
            &json_ctx,
            "s1",
            &disk_state,
            &disk_rev,
            None,
            Some(cache_dir.path()),
        )
        .unwrap();
        assert_eq!(disk_state.read_calls.load(Ordering::SeqCst), 1);
        assert_eq!(hot_text, direct_text);
        assert_eq!(hot_json, direct_json);

        let ctx_path = disk_cache_file_path(
            cache_dir.path(),
            "test",
            dir.path(),
            "s1",
            DISK_CACHE_SUFFIX_CTX,
        );
        let original_bytes = std::fs::read(&ctx_path).unwrap();
        std::fs::write(&ctx_path, &original_bytes[..original_bytes.len() / 2])
            .unwrap();
        let (_, recovered_text, warn) = exec_mock_with_disk(
            &text_ctx,
            "s1",
            &disk_state,
            &disk_rev,
            None,
            Some(cache_dir.path()),
        )
        .unwrap();
        assert!(warn.is_empty());
        assert_eq!(recovered_text, direct_text);
        assert_eq!(disk_state.read_calls.load(Ordering::SeqCst), 2);
        let (_, hit_again, _) = exec_mock_with_disk(
            &text_ctx,
            "s1",
            &disk_state,
            &disk_rev,
            None,
            Some(cache_dir.path()),
        )
        .unwrap();
        assert_eq!(hit_again, direct_text);
        assert_eq!(disk_state.read_calls.load(Ordering::SeqCst), 2);

        let mut damaged = std::fs::read(&ctx_path).unwrap();
        let mid_start = damaged.len() / 2;
        for b in &mut damaged[mid_start..] {
            *b = 0xFF;
        }
        std::fs::write(&ctx_path, &damaged).unwrap();
        let (_, recovered_json, _) = exec_mock_with_disk(
            &json_ctx,
            "s1",
            &disk_state,
            &disk_rev,
            None,
            Some(cache_dir.path()),
        )
        .unwrap();
        assert_eq!(recovered_json, direct_json);
        assert_eq!(disk_state.read_calls.load(Ordering::SeqCst), 3);
    }

    #[test]
    fn disk_read_decouples_details_slices_large_cjk_and_recovers_corruption() {
        let dir = TestDir::new();
        let cache_dir = TestDir::new();
        let session_path = dir.path().join("big");
        let giant_cjk = "中文段落测试😺abcdefgh\t".repeat(3_000);
        let content = format!("intro\n{giant_cjk}\nclosing needle\n");
        std::fs::write(&session_path, &content).unwrap();

        let state = MockState::new(dir.path().to_path_buf());
        let rev_calls = Arc::new(AtomicUsize::new(0));
        let start = page_op(
            "big",
            query_read::Request::Start(query_read::Options {
                limit: 1,
                max_chars: 9_000,
                order: query_read::Order::Asc,
                ..query_read::Options::default()
            }),
        );

        let (_, out1, _) = exec_mock_with_disk(
            &start,
            "big",
            &state,
            &rev_calls,
            None,
            Some(cache_dir.path()),
        )
        .unwrap();
        assert_eq!(state.read_calls.load(Ordering::SeqCst), 1);

        let read_path = disk_cache_file_path(
            cache_dir.path(),
            "test",
            dir.path(),
            "big",
            DISK_CACHE_SUFFIX_READ,
        );
        let details_path = disk_cache_file_path(
            cache_dir.path(),
            "test",
            dir.path(),
            "big",
            DISK_CACHE_SUFFIX_DETAILS,
        );
        assert!(read_path.exists());
        assert!(!details_path.exists());

        let direct_state = MockState::new(dir.path().to_path_buf());
        let direct_rev = Arc::new(AtomicUsize::new(0));
        let mut cursor = serde_json::from_slice::<serde_json::Value>(&out1)
            .unwrap()["data"]["next_cursor"]
            .as_str()
            .unwrap()
            .to_owned();
        let mut pages = 1usize;
        loop {
            let cont = page_op("big", query_read::Request::Continue(cursor));
            let (_, cached_out, _) = exec_mock_with_disk(
                &cont,
                "big",
                &state,
                &rev_calls,
                None,
                Some(cache_dir.path()),
            )
            .unwrap();
            let (_, direct_out, _) =
                exec_mock(&cont, "big", &direct_state, &direct_rev, None)
                    .unwrap();
            assert_eq!(cached_out, direct_out);
            pages += 1;
            let val: serde_json::Value =
                serde_json::from_slice(&cached_out).unwrap();
            match val["data"]["next_cursor"].as_str() {
                Some(next) => cursor = next.to_owned(),
                None => break,
            }
        }
        assert!(pages >= 6);
        assert_eq!(state.read_calls.load(Ordering::SeqCst), 1);

        let details_start = page_op(
            "big",
            query_read::Request::Start(query_read::Options {
                limit: 2,
                max_chars: 9_000,
                order: query_read::Order::Desc,
                details: true,
                ..query_read::Options::default()
            }),
        );
        let (_, det_cached, _) = exec_mock_with_disk(
            &details_start,
            "big",
            &state,
            &rev_calls,
            None,
            Some(cache_dir.path()),
        )
        .unwrap();
        let (_, det_direct, _) =
            exec_mock(&details_start, "big", &direct_state, &direct_rev, None)
                .unwrap();
        assert_eq!(det_cached, det_direct);
        assert_eq!(state.read_calls.load(Ordering::SeqCst), 1);

        let match_op = page_op(
            "big",
            query_read::Request::Start(query_read::Options {
                keyword: Some("closing needle".into()),
                ..query_read::Options::default()
            }),
        );
        let (_, m_cached, _) = exec_mock_with_disk(
            &match_op,
            "big",
            &state,
            &rev_calls,
            None,
            Some(cache_dir.path()),
        )
        .unwrap();
        let (_, m_direct, _) =
            exec_mock(&match_op, "big", &direct_state, &direct_rev, None)
                .unwrap();
        assert_eq!(m_cached, m_direct);
        assert_eq!(state.read_calls.load(Ordering::SeqCst), 1);

        let raw = std::fs::read(&read_path).unwrap();
        std::fs::write(&read_path, &raw[..raw.len() / 3]).unwrap();
        let (_, recovered, warn) = exec_mock_with_disk(
            &start,
            "big",
            &state,
            &rev_calls,
            None,
            Some(cache_dir.path()),
        )
        .unwrap();
        assert!(warn.is_empty());
        assert_eq!(recovered, out1);
        assert_eq!(state.read_calls.load(Ordering::SeqCst), 2);
    }

    #[test]
    fn disk_details_cache_decouples_from_visible_and_recovers_corruption() {
        let dir = TestDir::new();
        let cache_dir = TestDir::new();
        let session_path = dir.path().join("tools");
        std::fs::write(&session_path, "ask-1\nreply-1\nask-2\nreply-2\n")
            .unwrap();

        let mut state = MockState::new(dir.path().to_path_buf());
        state.attach_tool = true;
        let rev_calls = Arc::new(AtomicUsize::new(0));

        let vis_start = page_op(
            "tools",
            query_read::Request::Start(query_read::Options {
                limit: 1,
                order: query_read::Order::Asc,
                ..query_read::Options::default()
            }),
        );
        let (_, vis_out1, _) = exec_mock_with_disk(
            &vis_start,
            "tools",
            &state,
            &rev_calls,
            None,
            Some(cache_dir.path()),
        )
        .unwrap();
        assert_eq!(state.read_calls.load(Ordering::SeqCst), 1);
        let read_path = disk_cache_file_path(
            cache_dir.path(),
            "test",
            dir.path(),
            "tools",
            DISK_CACHE_SUFFIX_READ,
        );
        let details_path = disk_cache_file_path(
            cache_dir.path(),
            "test",
            dir.path(),
            "tools",
            DISK_CACHE_SUFFIX_DETAILS,
        );
        assert!(read_path.exists());
        assert!(!details_path.exists());

        let vis_cursor = serde_json::from_slice::<serde_json::Value>(&vis_out1)
            .unwrap()["data"]["next_cursor"]
            .as_str()
            .unwrap()
            .to_owned();
        let vis_cont =
            page_op("tools", query_read::Request::Continue(vis_cursor));
        let (_, vis_out2, _) = exec_mock_with_disk(
            &vis_cont,
            "tools",
            &state,
            &rev_calls,
            None,
            Some(cache_dir.path()),
        )
        .unwrap();
        assert_eq!(state.read_calls.load(Ordering::SeqCst), 1);

        let det_start = page_op(
            "tools",
            query_read::Request::Start(query_read::Options {
                limit: 1,
                max_chars: 2_500,
                order: query_read::Order::Desc,
                details: true,
                ..query_read::Options::default()
            }),
        );
        let (_, det_out1, _) = exec_mock_with_disk(
            &det_start,
            "tools",
            &state,
            &rev_calls,
            None,
            Some(cache_dir.path()),
        )
        .unwrap();
        assert_eq!(state.read_calls.load(Ordering::SeqCst), 2);
        assert!(details_path.exists());

        let mut direct_state = MockState::new(dir.path().to_path_buf());
        direct_state.attach_tool = true;
        let direct_rev = Arc::new(AtomicUsize::new(0));
        let mut cursor = serde_json::from_slice::<serde_json::Value>(&det_out1)
            .unwrap()["data"]["next_cursor"]
            .as_str()
            .unwrap()
            .to_owned();
        let mut det_pages = 1usize;
        loop {
            let cont = page_op("tools", query_read::Request::Continue(cursor));
            let (_, cached_out, _) = exec_mock_with_disk(
                &cont,
                "tools",
                &state,
                &rev_calls,
                None,
                Some(cache_dir.path()),
            )
            .unwrap();
            let (_, direct_out, _) =
                exec_mock(&cont, "tools", &direct_state, &direct_rev, None)
                    .unwrap();
            assert_eq!(cached_out, direct_out);
            det_pages += 1;
            let val: serde_json::Value =
                serde_json::from_slice(&cached_out).unwrap();
            match val["data"]["next_cursor"].as_str() {
                Some(next) => cursor = next.to_owned(),
                None => break,
            }
        }
        assert!(det_pages >= 5);
        assert_eq!(state.read_calls.load(Ordering::SeqCst), 2);

        let (_, vis_direct2, _) =
            exec_mock(&vis_cont, "tools", &direct_state, &direct_rev, None)
                .unwrap();
        assert_eq!(vis_out2, vis_direct2);

        let raw = std::fs::read(&details_path).unwrap();
        std::fs::write(&details_path, &raw[..raw.len() / 2]).unwrap();
        let (_, recovered, warn) = exec_mock_with_disk(
            &det_start,
            "tools",
            &state,
            &rev_calls,
            None,
            Some(cache_dir.path()),
        )
        .unwrap();
        assert!(warn.is_empty());
        assert_eq!(recovered, det_out1);
        assert_eq!(state.read_calls.load(Ordering::SeqCst), 3);
    }
}
