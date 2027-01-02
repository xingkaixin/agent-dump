use crate::providers::contract::{Provider, ProviderInfo};
use std::collections::HashSet;
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::sync::{Arc, LazyLock, Mutex, OnceLock};

pub struct Registration {
    pub info: ProviderInfo,
    pub open: fn() -> Box<dyn Provider>,
}

static REGISTRATIONS: &[Registration] = &[
    Registration {
        info: ProviderInfo {
            name: "opencode",
            display_name: "OpenCode",
            scheme: "opencode",
            identifier_label: "<session_id>",
            uri_prefixes: &[],
        },
        open: || {
            Box::new(crate::providers::sqlite::SqliteProvider::open(
                crate::providers::sqlite::Kind::OpenCode,
            ))
        },
    },
    Registration {
        info: ProviderInfo {
            name: "zcode",
            display_name: "ZCode",
            scheme: "zcode",
            identifier_label: "<session_id>",
            uri_prefixes: &[],
        },
        open: || {
            Box::new(crate::providers::sqlite::SqliteProvider::open(
                crate::providers::sqlite::Kind::ZCode,
            ))
        },
    },
    Registration {
        info: ProviderInfo {
            name: "codex",
            display_name: "Codex",
            scheme: "codex",
            identifier_label: "<session_id>",
            uri_prefixes: &["threads/"],
        },
        open: || Box::new(crate::providers::codex::Codex::open()),
    },
    Registration {
        info: ProviderInfo {
            name: "kimi",
            display_name: "Kimi",
            scheme: "kimi",
            identifier_label: "<session_id>",
            uri_prefixes: &[],
        },
        open: || Box::new(crate::providers::kimi::Kimi::open()),
    },
    Registration {
        info: ProviderInfo {
            name: "kimi-code",
            display_name: "Kimi-Code",
            scheme: "kimi-code",
            identifier_label: "<session_id>",
            uri_prefixes: &[],
        },
        open: || Box::new(crate::providers::kimi_code::KimiCode::open()),
    },
    Registration {
        info: ProviderInfo {
            name: "claudecode",
            display_name: "Claude Code",
            scheme: "claude",
            identifier_label: "<session_id>",
            uri_prefixes: &[],
        },
        open: || {
            Box::new(crate::providers::claude::Claude::open(
                crate::providers::claude::Kind::Claude,
            ))
        },
    },
    Registration {
        info: ProviderInfo {
            name: "qoder",
            display_name: "Qoder",
            scheme: "qoder",
            identifier_label: "<session_id>",
            uri_prefixes: &[],
        },
        open: || {
            Box::new(crate::providers::claude::Claude::open(
                crate::providers::claude::Kind::Qoder,
            ))
        },
    },
    Registration {
        info: ProviderInfo {
            name: "qoder-cn",
            display_name: "Qoder CN",
            scheme: "qoder-cn",
            identifier_label: "<session_id>",
            uri_prefixes: &[],
        },
        open: || {
            Box::new(crate::providers::claude::Claude::open(
                crate::providers::claude::Kind::QoderCn,
            ))
        },
    },
    Registration {
        info: ProviderInfo {
            name: "cursor",
            display_name: "Cursor",
            scheme: "cursor",
            identifier_label: "<composer_id>",
            uri_prefixes: &[],
        },
        open: || Box::new(crate::providers::cursor::Cursor::open()),
    },
    Registration {
        info: ProviderInfo {
            name: "droid",
            display_name: "Droid",
            scheme: "droid",
            identifier_label: "<session_id>",
            uri_prefixes: &[],
        },
        open: || Box::new(crate::providers::droid::Droid::open()),
    },
    Registration {
        info: ProviderInfo {
            name: "grok",
            display_name: "Grok",
            scheme: "grok",
            identifier_label: "<session_id>",
            uri_prefixes: &[],
        },
        open: || Box::new(crate::providers::grok::Grok::open()),
    },
    Registration {
        info: ProviderInfo {
            name: "pi",
            display_name: "Pi",
            scheme: "pi",
            identifier_label: "<session_id>",
            uri_prefixes: &[],
        },
        open: || {
            Box::new(crate::providers::pi::Pi::open(
                crate::providers::pi::Kind::Pi,
            ))
        },
    },
    Registration {
        info: ProviderInfo {
            name: "pi-roam",
            display_name: "Pi Roam",
            scheme: "pi-roam",
            identifier_label: "<session_id>",
            uri_prefixes: &[],
        },
        open: || Box::new(crate::providers::pi_roam::PiRoam::open()),
    },
    Registration {
        info: ProviderInfo {
            name: "omp",
            display_name: "oh-my-pi",
            scheme: "omp",
            identifier_label: "<session_id>",
            uri_prefixes: &[],
        },
        open: || {
            Box::new(crate::providers::pi::Pi::open(
                crate::providers::pi::Kind::Omp,
            ))
        },
    },
    Registration {
        info: ProviderInfo {
            name: "gemini-cli",
            display_name: "Gemini CLI",
            scheme: "gemini-cli",
            identifier_label: "<session_id>",
            uri_prefixes: &[],
        },
        open: || Box::new(crate::providers::gemini_cli::GeminiCli::open()),
    },
    Registration {
        info: ProviderInfo {
            name: "dsh",
            display_name: "DSH",
            scheme: "dsh",
            identifier_label: "<session_id>",
            uri_prefixes: &[],
        },
        open: || Box::new(crate::providers::dsh::Dsh::open()),
    },
    Registration {
        info: ProviderInfo {
            name: "dim",
            display_name: "Dim",
            scheme: "dim",
            identifier_label: "<session_id>",
            uri_prefixes: &[],
        },
        open: || Box::new(crate::providers::dim::Dim::open()),
    },
    Registration {
        info: ProviderInfo {
            name: "deepchat",
            display_name: "DeepChat",
            scheme: "deepchat",
            identifier_label: "<session_id>",
            uri_prefixes: &[],
        },
        open: || {
            Box::new(crate::providers::desktop::Desktop::open(
                crate::providers::desktop::Kind::DeepChat,
            ))
        },
    },
    Registration {
        info: ProviderInfo {
            name: "cherry",
            display_name: "Cherry Studio",
            scheme: "cherry",
            identifier_label: "topic-<id>",
            uri_prefixes: &[],
        },
        open: || {
            Box::new(crate::providers::desktop::Desktop::open(
                crate::providers::desktop::Kind::Cherry,
            ))
        },
    },
    Registration {
        info: ProviderInfo {
            name: "minimax",
            display_name: "MiniMax Code",
            scheme: "minimax",
            identifier_label: "<session_id>",
            uri_prefixes: &[],
        },
        open: || {
            Box::new(crate::providers::desktop::Desktop::open(
                crate::providers::desktop::Kind::MiniMax,
            ))
        },
    },
    Registration {
        info: ProviderInfo {
            name: "antigravity-cli",
            display_name: "Antigravity CLI",
            scheme: "antigravity-cli",
            identifier_label: "<conversation_id>",
            uri_prefixes: &[],
        },
        open: || {
            Box::new(crate::providers::antigravity_cli::AntigravityCli::open())
        },
    },
];
pub fn all() -> &'static [Registration] {
    REGISTRATIONS
}

pub fn for_name(name: &str) -> crate::Result<&'static Registration> {
    REGISTRATIONS
        .iter()
        .find(|registration| registration.info.name == name)
        .ok_or_else(|| {
            format!("Provider not implemented in Rust: {name}").into()
        })
}
pub fn for_uri(uri: &str) -> Option<(&'static Registration, &str)> {
    let (scheme, mut id) = uri.split_once("://")?;
    // Python's URI regex allows one trailing newline, outside the captured id.
    id = id.strip_suffix('\n').unwrap_or(id);
    if id.contains('\n') {
        return None;
    }
    let registration = REGISTRATIONS
        .iter()
        .find(|registration| registration.info.scheme == scheme)?;
    for prefix in registration.info.uri_prefixes {
        if let Some(stripped) = id.strip_prefix(prefix) {
            id = stripped;
            break;
        }
    }
    (!id.is_empty()).then_some((registration, id))
}

pub fn search_roots() -> crate::Result<Vec<String>> {
    let mut roots = Vec::new();
    for registration in all() {
        let provider = (registration.open)();
        roots.extend(
            crate::providers::contract::source_roots(provider.as_ref())?
                .into_iter()
                .map(|root| {
                    format!("{}: {root}", registration.info.display_name)
                }),
        );
    }
    Ok(roots)
}

pub(crate) fn canonicalize_with_tail(
    path: &std::path::Path,
) -> crate::Result<std::path::PathBuf> {
    let abs = std::path::absolute(path)?;
    let mut existing = abs.as_path();
    let mut tail = Vec::new();
    while !existing.exists() {
        let Some(name) = existing.file_name() else {
            break;
        };
        tail.push(name.to_os_string());
        let Some(parent) = existing.parent() else {
            break;
        };
        existing = parent;
    }
    let mut resolved = std::fs::canonicalize(existing).unwrap_or_else(|_| {
        crate::query::project_path(&crate::storage::source_io::path_text(
            existing,
        ))
        .unwrap_or_else(|_| existing.to_path_buf())
    });
    for part in tail.into_iter().rev() {
        resolved.push(part);
    }
    Ok(resolved)
}

pub(crate) fn path_within(
    target: &std::path::Path,
    root: &std::path::Path,
) -> bool {
    if target.starts_with(root) {
        return true;
    }
    #[cfg(any(target_os = "macos", windows))]
    {
        let mut target_parts = target.components();
        for root_part in root.components() {
            let Some(target_part) = target_parts.next() else {
                return false;
            };
            let r = root_part.as_os_str().to_string_lossy();
            let t = target_part.as_os_str().to_string_lossy();
            if !r.eq_ignore_ascii_case(&t) {
                return false;
            }
        }
        true
    }
    #[cfg(not(any(target_os = "macos", windows)))]
    {
        false
    }
}

const ROOT_ENV_VARS: &[&str] = &[
    "HOME",
    "USERPROFILE",
    "HOMEDRIVE",
    "HOMEPATH",
    "APPDATA",
    "LOCALAPPDATA",
    "XDG_CONFIG_HOME",
    "XDG_DATA_HOME",
    "CLAUDE_CONFIG_DIR",
    "CLAUDE_CONFIG_DIRS",
    "QODER_CONFIG_DIR",
    "QODERCN_CONFIG_DIR",
    "CODEX_HOME",
    "OPENCODE_DB",
    "CURSOR_DATA_PATH",
    "FACTORY_HOME_OVERRIDE",
    "KIMI_SHARE_DIR",
    "KIMI_CODE_HOME",
    "GROK_HOME",
    "PI_CODING_AGENT_SESSION_DIR",
    "PI_CODING_AGENT_DIR",
    "PI_HOME",
    "PI_ROAM_DATA_DIR",
    "GEMINI_CLI_HOME",
    "DSH_HOME",
    "DIMCODE_HOME",
    "DEEPCHAT_USER_DATA_DIR",
    "CHERRYSTUDIO_USER_DATA_DIR",
    "CHERRY_STUDIO_USER_DATA_DIR",
    "MINIMAX_DATA_DIR",
    "MAVIS_DATA_DIR",
    "AGY_CONVERSATIONS_DIR",
    "T3CODE_HOME",
];

#[derive(PartialEq, Eq)]
struct RootSnapshotKey {
    env: Vec<Option<OsString>>,
    cwd: Option<PathBuf>,
}

impl RootSnapshotKey {
    fn current() -> Self {
        Self {
            env: ROOT_ENV_VARS.iter().map(std::env::var_os).collect(),
            cwd: std::env::current_dir().ok(),
        }
    }
}

pub(crate) struct RootSnapshot {
    pub protected_canonical: Vec<PathBuf>,
    pub cache_guard_canonical: Vec<PathBuf>,
    pub owned_roots: Vec<(PathBuf, usize)>,
    pub cache_guard_failed: bool,
}

impl RootSnapshot {
    fn build() -> Self {
        let mut protected_raw: HashSet<PathBuf> = HashSet::new();
        let mut cache_raw: HashSet<PathBuf> = HashSet::new();
        for registration in all() {
            let mut provider = (registration.open)();
            if let Ok(protected) = provider.protected_roots() {
                for root in protected {
                    let archive = root.join("archived_sessions");
                    if archive.exists() {
                        cache_raw.insert(archive);
                    }
                    cache_raw.insert(root.clone());
                    protected_raw.insert(root);
                }
            }
            if let Ok(search_roots) = provider.search_roots() {
                for (_, root) in search_roots {
                    if root.exists() {
                        cache_raw.insert(root);
                    }
                }
            }
        }

        let mut protected_canonical = Vec::with_capacity(protected_raw.len());
        let mut seen_protected = HashSet::with_capacity(protected_raw.len());
        let mut cache_guard_canonical = Vec::with_capacity(cache_raw.len());
        let mut seen_guard = HashSet::with_capacity(cache_raw.len());
        let mut owned_roots = Vec::with_capacity(cache_raw.len() * 2);
        let mut seen_owned = HashSet::with_capacity(cache_raw.len() * 2);
        let mut cache_guard_failed = false;

        for root in cache_raw {
            let is_protected = protected_raw.contains(&root);
            let Ok(resolved) = canonicalize_with_tail(&root) else {
                cache_guard_failed = true;
                continue;
            };
            if is_protected && seen_protected.insert(resolved.clone()) {
                protected_canonical.push(resolved.clone());
            }
            if seen_guard.insert(resolved.clone()) {
                cache_guard_canonical.push(resolved.clone());
            }
            if let Ok(abs_root) = std::path::absolute(&root)
                && seen_owned.insert(abs_root.clone())
            {
                let depth = abs_root.components().count();
                owned_roots.push((abs_root, depth));
            }
            if seen_owned.insert(resolved.clone()) {
                let depth = resolved.components().count();
                owned_roots.push((resolved, depth));
            }
        }
        owned_roots.sort_by(|a, b| b.1.cmp(&a.1));

        Self {
            protected_canonical,
            cache_guard_canonical,
            owned_roots,
            cache_guard_failed,
        }
    }
}

#[derive(Default)]
struct RootScopeState {
    depth: usize,
    key: Option<RootSnapshotKey>,
    slot: Option<Arc<OnceLock<Arc<RootSnapshot>>>>,
}

static ROOT_SCOPE: LazyLock<Mutex<RootScopeState>> =
    LazyLock::new(|| Mutex::new(RootScopeState::default()));

/// Shares a single resolved provider-root snapshot across all guards within
/// the scope while keying on environment variables and cwd for test isolation.
pub struct RootSnapshotGuard(());

impl Drop for RootSnapshotGuard {
    fn drop(&mut self) {
        let mut state = ROOT_SCOPE.lock().unwrap();
        state.depth = state.depth.saturating_sub(1);
        if state.depth == 0 {
            state.key = None;
            state.slot = None;
        }
    }
}

pub fn root_snapshot_scope() -> RootSnapshotGuard {
    ROOT_SCOPE.lock().unwrap().depth += 1;
    RootSnapshotGuard(())
}

pub(crate) fn root_snapshot() -> Arc<RootSnapshot> {
    let slot = {
        let mut state = ROOT_SCOPE.lock().unwrap();
        if state.depth == 0 {
            None
        } else {
            let key = RootSnapshotKey::current();
            if state.key.as_ref() != Some(&key) || state.slot.is_none() {
                state.key = Some(key);
                state.slot = Some(Arc::new(OnceLock::new()));
            }
            state.slot.clone()
        }
    };
    let Some(slot) = slot else {
        return Arc::new(RootSnapshot::build());
    };
    Arc::clone(slot.get_or_init(|| Arc::new(RootSnapshot::build())))
}

pub fn inside_source(path: &Path) -> crate::Result<bool> {
    let target = canonicalize_with_tail(path)?;
    let snapshot = root_snapshot();
    Ok(snapshot
        .protected_canonical
        .iter()
        .any(|root| path_within(&target, root)))
}

pub fn uri_examples() -> Vec<String> {
    let mut examples = Vec::new();
    for registration in all() {
        let info = &registration.info;
        examples.push(format!("- {}://{}", info.scheme, info.identifier_label));
        examples.extend(info.uri_prefixes.iter().map(|prefix| {
            format!("- {}://{prefix}{}", info.scheme, info.identifier_label)
        }));
    }
    examples
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn root_snapshot_scope_reuses_snapshot_across_calls() {
        let _guard = root_snapshot_scope();
        let first = root_snapshot();
        let second = root_snapshot();
        assert!(Arc::ptr_eq(&first, &second));
    }
}
