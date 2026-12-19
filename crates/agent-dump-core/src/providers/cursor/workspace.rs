use crate::compat::value::text;
use serde_json::Value;
use std::collections::{HashMap, HashSet};
use std::path::{Component, Path, PathBuf};
use std::sync::{LazyLock, Mutex};
use std::time::SystemTime;

#[derive(Clone, Debug, PartialEq, Eq)]
struct FileStamp {
    len: u64,
    modified: Option<SystemTime>,
    #[cfg(unix)]
    dev: u64,
    #[cfg(unix)]
    ino: u64,
}

impl FileStamp {
    fn from_path(path: &Path) -> Option<Self> {
        let metadata = std::fs::metadata(path).ok()?;
        #[cfg(unix)]
        let (dev, ino) = {
            use std::os::unix::fs::MetadataExt;
            (metadata.dev(), metadata.ino())
        };
        Some(Self {
            len: metadata.len(),
            modified: metadata.modified().ok(),
            #[cfg(unix)]
            dev,
            #[cfg(unix)]
            ino,
        })
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct WorkspaceMetadata {
    workspace_json: FileStamp,
    state_db: Option<FileStamp>,
    state_wal: Option<FileStamp>,
}

#[derive(Clone)]
struct CachedWorkspace {
    metadata: WorkspaceMetadata,
    entry: Option<(String, HashSet<String>)>,
}

static CACHE: LazyLock<Mutex<HashMap<PathBuf, CachedWorkspace>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

pub fn directories(
    user: &Path,
    target_ids: &HashSet<&str>,
) -> HashMap<String, String> {
    let mut result = HashMap::new();
    if target_ids.is_empty() {
        return result;
    }
    let Ok(entries) = std::fs::read_dir(user.join("workspaceStorage")) else {
        return result;
    };
    let mut entries: Vec<_> = entries.flatten().collect();
    entries.sort_by_key(|entry| std::cmp::Reverse(entry.file_name()));
    let mut remaining: HashSet<&str> = target_ids.iter().copied().collect();
    for entry in entries {
        if !entry.file_type().is_ok_and(|kind| kind.is_dir()) {
            continue;
        }
        let Some((directory, ids)) = load_workspace(&entry.path()) else {
            continue;
        };
        let mut matched = Vec::new();
        for &id in &remaining {
            if ids.contains(id) {
                matched.push(id);
            }
        }
        for id in matched {
            remaining.remove(id);
            result.insert(id.to_owned(), directory.clone());
        }
        if remaining.is_empty() {
            break;
        }
    }
    result
}

fn load_workspace(path: &Path) -> Option<(String, HashSet<String>)> {
    let workspace_json_path = path.join("workspace.json");
    let workspace_json = FileStamp::from_path(&workspace_json_path)?;
    let state_db_path = path.join("state.vscdb");
    let state_db = FileStamp::from_path(&state_db_path);
    let mut wal_os = state_db_path.as_os_str().to_owned();
    wal_os.push("-wal");
    let state_wal = FileStamp::from_path(Path::new(&wal_os));
    let metadata = WorkspaceMetadata {
        workspace_json,
        state_db,
        state_wal,
    };
    if let Some(cached) = {
        let cache = CACHE.lock().unwrap();
        cache
            .get(path)
            .filter(|cached| cached.metadata == metadata)
            .map(|cached| cached.entry.clone())
    } {
        return cached;
    }
    let entry = std::fs::read(&workspace_json_path)
        .ok()
        .and_then(|bytes| serde_json::from_slice::<Value>(&bytes).ok())
        .and_then(|value| folder(&value))
        .map(|directory| {
            let ids = if metadata.state_db.is_some() {
                composer_ids(&state_db_path)
            } else {
                HashSet::new()
            };
            (directory, ids)
        });
    CACHE.lock().unwrap().insert(
        path.to_path_buf(),
        CachedWorkspace {
            metadata,
            entry: entry.clone(),
        },
    );
    entry
}

fn folder(workspace: &Value) -> Option<String> {
    let uri = [&workspace["folder"], &workspace["workspace"]]
        .into_iter()
        .map(text)
        .find(|value| !value.is_empty())?;
    decode(uri.strip_prefix("file://").unwrap_or(uri))
        .map(|path| normalize(&path))
}

fn composer_ids(database: &Path) -> HashSet<String> {
    let Ok(connection) =
        crate::providers::sqlite::connection::connect(database)
    else {
        return HashSet::new();
    };
    let Ok(raw) = connection.query_row(
        "SELECT value FROM ItemTable WHERE key = 'composer.composerData'",
        [],
        |row| row.get::<_, String>(0),
    ) else {
        return HashSet::new();
    };
    let Ok(data) = serde_json::from_str::<Value>(&raw) else {
        return HashSet::new();
    };
    data["allComposers"]
        .as_array()
        .or_else(|| data.as_array())
        .into_iter()
        .flatten()
        .filter_map(|composer| {
            [&composer["composerId"], &composer["id"]]
                .into_iter()
                .map(text)
                .find(|id| !id.is_empty())
                .map(str::to_owned)
        })
        .collect()
}

fn decode(value: &str) -> Option<String> {
    let mut bytes = Vec::with_capacity(value.len());
    let mut iter = value.bytes();
    while let Some(byte) = iter.next() {
        if byte == b'%' {
            let high = char::from(iter.next()?).to_digit(16)?;
            let low = char::from(iter.next()?).to_digit(16)?;
            bytes.push(u8::try_from(high * 16 + low).ok()?);
        } else {
            bytes.push(byte);
        }
    }
    String::from_utf8(bytes).ok()
}

fn normalize(value: &str) -> String {
    let mut path = PathBuf::new();
    for part in Path::new(value).components() {
        match part {
            Component::CurDir => {}
            Component::ParentDir
                if path.file_name().is_some_and(|name| name != "..") =>
            {
                path.pop();
            }
            _ => path.push(part.as_os_str()),
        }
    }
    let mut result = path.to_string_lossy().into_owned();
    if result.is_empty() {
        result.push('.');
    }
    if value.ends_with(std::path::MAIN_SEPARATOR)
        && !result.ends_with(std::path::MAIN_SEPARATOR)
    {
        result.push(std::path::MAIN_SEPARATOR);
    }
    result
}
