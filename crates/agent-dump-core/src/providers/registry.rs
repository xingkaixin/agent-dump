use crate::providers::contract::{Provider, ProviderInfo};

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

pub fn inside_source(path: &std::path::Path) -> crate::Result<bool> {
    let target = canonicalize_with_tail(path)?;
    Ok(all().iter().any(|registration| {
        let mut provider = (registration.open)();
        provider
            .protected_roots()
            .and_then(|roots| {
                for root in roots {
                    if path_within(&target, &canonicalize_with_tail(&root)?) {
                        return Ok(true);
                    }
                }
                Ok(false)
            })
            .unwrap_or(false)
    }))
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
