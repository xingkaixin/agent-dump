use crate::compat::value::text;
use crate::providers::serde_stream::{KeySeed, OptStrSeed, ignore_other};
use crate::providers::sqlite::cache::{
    CachedWorkspaceRow, SqliteDiscoveryCache, SqliteFileSignature, db_key,
    workspace_signature,
};
use crate::providers::sqlite::connection::Hasher64;
use rusqlite::types::ValueRef;
use serde_json::Value;
use std::collections::{HashMap, HashSet};
use std::ffi::OsString;
use std::path::{Component, Path, PathBuf};
use std::sync::{LazyLock, Mutex};

type WorkspaceRecord = Option<(String, Vec<String>)>;

#[derive(Clone)]
struct CachedWorkspace {
    stamp: String,
    entry: WorkspaceRecord,
}

static CACHE: LazyLock<Mutex<HashMap<PathBuf, CachedWorkspace>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

pub struct WorkspaceEntryMeta {
    name: Option<String>,
    path: PathBuf,
    sig: Option<SqliteFileSignature>,
}

pub struct WorkspaceScan {
    storage_root: PathBuf,
    entries: Vec<WorkspaceEntryMeta>,
    pub fingerprint: String,
}

fn list_workspace_dirs(ws_root: &Path) -> Vec<(OsString, PathBuf)> {
    let Ok(entries) = std::fs::read_dir(ws_root) else {
        return Vec::new();
    };
    let mut dirs: Vec<(OsString, PathBuf)> = entries
        .flatten()
        .filter(|entry| entry.file_type().is_ok_and(|kind| kind.is_dir()))
        .map(|entry| (entry.file_name(), entry.path()))
        .collect();
    dirs.sort_by(|a, b| b.0.cmp(&a.0));
    dirs
}

fn compute_signatures(
    dirs: Vec<(OsString, PathBuf)>,
) -> Vec<WorkspaceEntryMeta> {
    if dirs.len() >= 32 {
        let mut out = Vec::with_capacity(dirs.len());
        let _ = crate::parallel::ordered(
            &dirs,
            |(name, path)| {
                let sig = workspace_signature(path);
                (name.to_str().map(str::to_owned), path.clone(), sig)
            },
            |(name, path, sig)| {
                out.push(WorkspaceEntryMeta { name, path, sig });
                Ok(())
            },
        );
        return out;
    }
    dirs.into_iter()
        .map(|(name, path)| {
            let sig = workspace_signature(&path);
            WorkspaceEntryMeta {
                name: name.to_str().map(str::to_owned),
                path,
                sig,
            }
        })
        .collect()
}

pub fn scan(user: &Path) -> WorkspaceScan {
    let storage_root = user.join("workspaceStorage");
    let dirs = list_workspace_dirs(&storage_root);
    if dirs.is_empty() {
        return WorkspaceScan {
            storage_root,
            entries: Vec::new(),
            fingerprint: "none".to_owned(),
        };
    }
    let entries = compute_signatures(dirs);
    let mut h = Hasher64::default();
    for entry in &entries {
        if let Some(name) = &entry.name {
            h.write_str(name);
        } else {
            h.write_str(&entry.path.to_string_lossy());
        }
        if let Some(sig) = &entry.sig {
            h.write_str(&sig.full);
        } else {
            h.write_u64(0);
        }
    }
    let fingerprint = format!("{:016x}:{}", h.finish(), entries.len());
    WorkspaceScan {
        storage_root,
        entries,
        fingerprint,
    }
}

pub fn directories(
    user: &Path,
    target_ids: &HashSet<&str>,
) -> HashMap<String, String> {
    let mut result = HashMap::new();
    if target_ids.is_empty() {
        return result;
    }
    let storage_root = user.join("workspaceStorage");
    let dirs = list_workspace_dirs(&storage_root);
    if dirs.is_empty() {
        return result;
    }
    let storage_key = db_key(&storage_root);
    let mut store = storage_key.as_ref().and_then(|_| {
        SqliteDiscoveryCache::open_for_sources(std::slice::from_ref(
            &storage_root,
        ))
    });
    let db_cached = store
        .as_ref()
        .zip(storage_key.as_deref())
        .map(|(s, k)| s.load_cursor_workspaces(k))
        .unwrap_or_default();
    let mut remaining: HashSet<&str> = target_ids.iter().copied().collect();
    let mut new_rows: Vec<(String, CachedWorkspaceRow)> = Vec::new();

    // Process in Reverse(file_name) chunks so single-ID lookups stop early
    // without stating or opening later workspaces while preserving precedence.
    for chunk in dirs.chunks(32) {
        let metas = compute_signatures(chunk.to_vec());
        resolve_chunk(
            &metas,
            &db_cached,
            &mut remaining,
            &mut result,
            &mut new_rows,
        );
        if remaining.is_empty() {
            break;
        }
    }

    if let (Some(s), Some(k)) = (store.as_mut(), storage_key.as_deref()) {
        s.put_cursor_workspaces(k, &new_rows);
    }
    result
}

pub fn directories_from_scan(
    scan: &WorkspaceScan,
    target_ids: &HashSet<&str>,
    mut cache: Option<&mut SqliteDiscoveryCache>,
) -> HashMap<String, String> {
    let mut result = HashMap::new();
    if target_ids.is_empty() || scan.entries.is_empty() {
        return result;
    }
    let storage_key = db_key(&scan.storage_root);
    let db_cached = cache
        .as_deref()
        .zip(storage_key.as_deref())
        .map(|(s, k)| s.load_cursor_workspaces(k))
        .unwrap_or_default();
    let mut remaining: HashSet<&str> = target_ids.iter().copied().collect();
    let mut new_rows: Vec<(String, CachedWorkspaceRow)> = Vec::new();
    resolve_chunk(
        &scan.entries,
        &db_cached,
        &mut remaining,
        &mut result,
        &mut new_rows,
    );
    if let (Some(s), Some(k)) = (cache.as_mut(), storage_key.as_deref()) {
        s.put_cursor_workspaces(k, &new_rows);
    }
    result
}

fn resolve_chunk(
    metas: &[WorkspaceEntryMeta],
    db_cached: &HashMap<String, CachedWorkspaceRow>,
    remaining: &mut HashSet<&str>,
    result: &mut HashMap<String, String>,
    new_rows: &mut Vec<(String, CachedWorkspaceRow)>,
) {
    let mut resolved: Vec<Option<WorkspaceRecord>> = vec![None; metas.len()];
    let mut misses: Vec<usize> = Vec::new();
    let mut mem_updates: Vec<(PathBuf, CachedWorkspace)> = Vec::new();
    {
        let mem_cache = CACHE.lock().unwrap();
        for (idx, meta) in metas.iter().enumerate() {
            let Some(sig) = &meta.sig else {
                resolved[idx] = Some(None);
                continue;
            };
            if let Some(hit) = mem_cache
                .get(&meta.path)
                .filter(|cached| cached.stamp == sig.full)
            {
                resolved[idx] = Some(hit.entry.clone());
                continue;
            }
            if let Some(name) = meta.name.as_deref()
                && let Some(row) = db_cached.get(name)
                && row.stamp == sig.full
            {
                let entry = row
                    .directory
                    .clone()
                    .map(|dir| (dir, row.composer_ids.clone()));
                mem_updates.push((
                    meta.path.clone(),
                    CachedWorkspace {
                        stamp: sig.full.clone(),
                        entry: entry.clone(),
                    },
                ));
                resolved[idx] = Some(entry);
                continue;
            }
            misses.push(idx);
        }
        drop(mem_cache);
    }
    if !mem_updates.is_empty() {
        let mut mem_cache = CACHE.lock().unwrap();
        for (path, entry) in mem_updates {
            mem_cache.insert(path, entry);
        }
        drop(mem_cache);
    }

    // If an earlier cached prefix already matched every target, skip misses.
    let first_miss = misses.first().copied().unwrap_or(metas.len());
    for slot in &resolved[..first_miss] {
        if let Some(Some((directory, ids))) = slot {
            apply_workspace(directory, ids, remaining, result);
            if remaining.is_empty() {
                return;
            }
        }
    }

    if !misses.is_empty() {
        let mut loaded: Vec<(usize, WorkspaceRecord, Option<String>)> =
            Vec::with_capacity(misses.len());
        if misses.len() >= 2 {
            let _ = crate::parallel::ordered(
                &misses,
                |&idx| {
                    let meta = &metas[idx];
                    let entry = load_workspace_disk(&meta.path);
                    let final_stamp = meta.sig.as_ref().and_then(|before| {
                        workspace_signature(&meta.path).and_then(|after| {
                            (before.core == after.core).then_some(after.full)
                        })
                    });
                    (idx, entry, final_stamp)
                },
                |item| {
                    loaded.push(item);
                    Ok(())
                },
            );
        } else {
            for &idx in &misses {
                let meta = &metas[idx];
                let entry = load_workspace_disk(&meta.path);
                let final_stamp = meta.sig.as_ref().and_then(|before| {
                    workspace_signature(&meta.path).and_then(|after| {
                        (before.core == after.core).then_some(after.full)
                    })
                });
                loaded.push((idx, entry, final_stamp));
            }
        }
        let mut mem_inserts: Vec<(PathBuf, CachedWorkspace)> =
            Vec::with_capacity(loaded.len());
        for (idx, entry, final_stamp) in loaded {
            let meta = &metas[idx];
            if let Some(stamp) = final_stamp {
                mem_inserts.push((
                    meta.path.clone(),
                    CachedWorkspace {
                        stamp: stamp.clone(),
                        entry: entry.clone(),
                    },
                ));
                if let Some(name) = &meta.name {
                    let (directory, composer_ids) = match &entry {
                        Some((dir, ids)) => (Some(dir.clone()), ids.clone()),
                        None => (None, Vec::new()),
                    };
                    new_rows.push((
                        name.clone(),
                        CachedWorkspaceRow {
                            stamp,
                            directory,
                            composer_ids,
                        },
                    ));
                }
            }
            resolved[idx] = Some(entry);
        }
        if !mem_inserts.is_empty() {
            let mut mem_cache = CACHE.lock().unwrap();
            for (path, entry) in mem_inserts {
                mem_cache.insert(path, entry);
            }
            drop(mem_cache);
        }
    }

    for slot in &resolved[first_miss..] {
        if let Some(Some((directory, ids))) = slot {
            apply_workspace(directory, ids, remaining, result);
            if remaining.is_empty() {
                return;
            }
        }
    }
}

fn apply_workspace(
    directory: &str,
    ids: &[String],
    remaining: &mut HashSet<&str>,
    result: &mut HashMap<String, String>,
) {
    if ids.is_empty() {
        return;
    }
    let mut matched = Vec::new();
    for &id in remaining.iter() {
        if ids
            .binary_search_by(|candidate| candidate.as_str().cmp(id))
            .is_ok()
        {
            matched.push(id);
        }
    }
    for id in matched {
        remaining.remove(id);
        result.insert(id.to_owned(), directory.to_owned());
    }
}

fn load_workspace_disk(path: &Path) -> Option<(String, Vec<String>)> {
    let workspace_json_path = path.join("workspace.json");
    let bytes = std::fs::read(&workspace_json_path).ok()?;
    let value = serde_json::from_slice::<Value>(&bytes).ok()?;
    let directory = folder(&value)?;
    let state_db_path = path.join("state.vscdb");
    let ids = if state_db_path.is_file() {
        composer_ids(&state_db_path)
    } else {
        Vec::new()
    };
    Some((directory, ids))
}

fn folder(workspace: &Value) -> Option<String> {
    let uri = [&workspace["folder"], &workspace["workspace"]]
        .into_iter()
        .map(text)
        .find(|value| !value.is_empty())?;
    decode(uri.strip_prefix("file://").unwrap_or(uri))
        .map(|path| normalize(&path))
}

struct ComposerEntrySeed;
impl<'de> serde::de::DeserializeSeed<'de> for ComposerEntrySeed {
    type Value = Option<String>;

    fn deserialize<D: serde::Deserializer<'de>>(
        self,
        deserializer: D,
    ) -> Result<Option<String>, D::Error> {
        struct V;
        impl<'de> serde::de::Visitor<'de> for V {
            type Value = Option<String>;

            fn expecting(
                &self,
                formatter: &mut std::fmt::Formatter<'_>,
            ) -> std::fmt::Result {
                formatter.write_str("a composer entry")
            }

            fn visit_map<A: serde::de::MapAccess<'de>>(
                self,
                mut map: A,
            ) -> Result<Option<String>, A::Error> {
                let mut composer_id: Option<String> = None;
                let mut id: Option<String> = None;
                while let Some(key) = map.next_key_seed(KeySeed)? {
                    match key.as_ref() {
                        "composerId" => {
                            composer_id = map
                                .next_value_seed(OptStrSeed)?
                                .filter(|s| !s.is_empty())
                                .map(std::borrow::Cow::into_owned);
                        }
                        "id" => {
                            id = map
                                .next_value_seed(OptStrSeed)?
                                .filter(|s| !s.is_empty())
                                .map(std::borrow::Cow::into_owned);
                        }
                        _ => {
                            map.next_value::<serde::de::IgnoredAny>()?;
                        }
                    }
                }
                Ok(composer_id.or(id))
            }

            ignore_other!(None, int, bool, str, seq);
        }
        deserializer.deserialize_any(V)
    }
}

struct ComposerListSeed;
impl<'de> serde::de::DeserializeSeed<'de> for ComposerListSeed {
    type Value = Option<Vec<String>>;

    fn deserialize<D: serde::Deserializer<'de>>(
        self,
        deserializer: D,
    ) -> Result<Option<Vec<String>>, D::Error> {
        struct V;
        impl<'de> serde::de::Visitor<'de> for V {
            type Value = Option<Vec<String>>;

            fn expecting(
                &self,
                formatter: &mut std::fmt::Formatter<'_>,
            ) -> std::fmt::Result {
                formatter.write_str("a composer array")
            }

            fn visit_seq<A: serde::de::SeqAccess<'de>>(
                self,
                mut seq: A,
            ) -> Result<Option<Vec<String>>, A::Error> {
                let mut ids = Vec::new();
                while let Some(entry) =
                    seq.next_element_seed(ComposerEntrySeed)?
                {
                    if let Some(id) = entry {
                        ids.push(id);
                    }
                }
                Ok(Some(ids))
            }

            ignore_other!(None, int, bool, str, map);
        }
        deserializer.deserialize_any(V)
    }
}

fn parse_composer_ids_stream(bytes: &[u8]) -> Vec<String> {
    struct RootVisitor;
    impl<'de> serde::de::Visitor<'de> for RootVisitor {
        type Value = Vec<String>;

        fn expecting(
            &self,
            formatter: &mut std::fmt::Formatter<'_>,
        ) -> std::fmt::Result {
            formatter.write_str("composer.composerData JSON")
        }

        fn visit_map<A: serde::de::MapAccess<'de>>(
            self,
            mut map: A,
        ) -> Result<Vec<String>, A::Error> {
            let mut ids: Option<Vec<String>> = None;
            while let Some(key) = map.next_key_seed(KeySeed)? {
                if key.as_ref() == "allComposers" {
                    ids = map.next_value_seed(ComposerListSeed)?;
                } else {
                    map.next_value::<serde::de::IgnoredAny>()?;
                }
            }
            Ok(ids.unwrap_or_default())
        }

        fn visit_seq<A: serde::de::SeqAccess<'de>>(
            self,
            mut seq: A,
        ) -> Result<Vec<String>, A::Error> {
            let mut ids = Vec::new();
            while let Some(entry) = seq.next_element_seed(ComposerEntrySeed)? {
                if let Some(id) = entry {
                    ids.push(id);
                }
            }
            Ok(ids)
        }

        ignore_other!(Vec::new(), int, bool, str);
    }

    let Ok(text_str) = std::str::from_utf8(bytes) else {
        return Vec::new();
    };
    let mut de = serde_json::Deserializer::from_str(text_str);
    let Ok(mut ids) =
        serde::Deserializer::deserialize_any(&mut de, RootVisitor)
    else {
        return Vec::new();
    };
    if de.end().is_err() {
        return Vec::new();
    }
    ids.sort_unstable();
    ids.dedup();
    ids
}

fn composer_ids(database: &Path) -> Vec<String> {
    let Ok(connection) =
        crate::providers::sqlite::connection::connect(database)
    else {
        return Vec::new();
    };
    let Ok(mut stmt) = connection.prepare(
        "SELECT value FROM ItemTable WHERE key = 'composer.composerData'",
    ) else {
        return Vec::new();
    };
    let Ok(mut rows) = stmt.query([]) else {
        return Vec::new();
    };
    let Ok(Some(row)) = rows.next() else {
        return Vec::new();
    };
    match row.get_ref(0) {
        Ok(ValueRef::Text(bytes)) => parse_composer_ids_stream(bytes),
        _ => Vec::new(),
    }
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_composer_ids_stream_handles_object_array_and_fallback_id() {
        let obj = br#"{"allComposers":[{"composerId":"c2","extra":{"nested":[1,2]}},{"id":"c1","composerId":""},{"composerId":"c2"},123]}"#;
        assert_eq!(parse_composer_ids_stream(obj), vec!["c1", "c2"]);

        let arr = br#"[{"id":"a1"},{"composerId":"a2","id":"ignored"}]"#;
        assert_eq!(parse_composer_ids_stream(arr), vec!["a1", "a2"]);

        assert!(parse_composer_ids_stream(b"not json").is_empty());
        assert!(parse_composer_ids_stream(b"{} trailing").is_empty());
    }
}
