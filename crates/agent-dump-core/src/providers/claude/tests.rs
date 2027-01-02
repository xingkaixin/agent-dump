use super::*;
use crate::session::usage::SessionUsage;
use serde_json::json;

const STAMP: &str = "2026-02-01T10:00:00Z";

fn write_jsonl(path: &Path, records: &[Value]) {
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    let mut bytes = Vec::new();
    for record in records {
        serde_json::to_writer(&mut bytes, record).unwrap();
        bytes.push(b'\n');
    }
    std::fs::write(path, bytes).unwrap();
}

fn user_record(id: &str, text: &str) -> Value {
    json!({
        "type": "user",
        "uuid": id,
        "timestamp": STAMP,
        "cwd": "/workspace/demo",
        "version": "1.0",
        "message": {
            "role": "user",
            "content": text,
        }
    })
}

fn assistant_record(
    id: &str,
    request_id: &str,
    model: &str,
    text: Option<&str>,
    usage: &Value,
) -> Value {
    let content = text.map_or_else(Vec::new, |body| {
        vec![json!({"type": "text", "text": body})]
    });
    json!({
        "type": "assistant",
        "uuid": id,
        "requestId": request_id,
        "timestamp": STAMP,
        "cwd": "/workspace/demo",
        "version": "1.0",
        "message": {
            "role": "assistant",
            "model": model,
            "content": content,
            "usage": usage,
        }
    })
}

fn base_env(root: &Path) -> ClaudeEnv {
    ClaudeEnv {
        config_dirs: None,
        config_dir: None,
        home: Some(root.join("home")),
        xdg_config_home: None,
        macos: true,
        windows: false,
        fallback: root.join("fallback-claudecode"),
    }
}

fn discover_map(provider: &mut Claude) -> HashMap<String, Session> {
    let discovery = provider.discover(Window::All, &mut |_| Ok(())).unwrap();
    discovery
        .sessions
        .into_iter()
        .map(|session| (session.id.clone(), session))
        .collect()
}

#[test]
fn cache_creation_tiers_fallback_without_double_counting() {
    let dir = tempfile::tempdir().unwrap();
    let cfg = dir.path().join("claude-cfg");
    let session_path = cfg.join("projects/-workspace-demo/s-cache.jsonl");
    write_jsonl(
        &session_path,
        &[
            user_record("u1", "Test cache tiers"),
            // Absent cache_creation_input_tokens -> sum 5m + 1h (30 + 20 = 50).
            assistant_record(
                "a1",
                "req-1",
                "claude-sonnet-4-6",
                Some("One"),
                &json!({
                    "input_tokens": 100,
                    "output_tokens": 10,
                    "cache_read_input_tokens": 200,
                    "cache_creation": {
                        "ephemeral_5m_input_tokens": 30,
                        "ephemeral_1h_input_tokens": 20
                    }
                }),
            ),
            // Explicit null cache_creation_input_tokens -> sum 5m + 1h (12 + 8 = 20).
            assistant_record(
                "a2",
                "req-2",
                "claude-sonnet-4-6",
                Some("Two"),
                &json!({
                    "input_tokens": 50,
                    "output_tokens": 5,
                    "cache_creation_input_tokens": null,
                    "cache_creation": {
                        "ephemeral_5m_input_tokens": 12,
                        "ephemeral_1h_input_tokens": 8
                    }
                }),
            ),
            // Present numeric cache_creation_input_tokens -> use 40, do not double-count.
            assistant_record(
                "a3",
                "req-3",
                "claude-sonnet-4-6",
                Some("Three"),
                &json!({
                    "input_tokens": 60,
                    "output_tokens": 15,
                    "cache_creation_input_tokens": 40,
                    "cache_creation": {
                        "ephemeral_5m_input_tokens": 30,
                        "ephemeral_1h_input_tokens": 10
                    }
                }),
            ),
            // Present numeric 0 -> do not fall back to nested tiers.
            assistant_record(
                "a4",
                "req-4",
                "claude-sonnet-4-6",
                Some("Four"),
                &json!({
                    "input_tokens": 10,
                    "output_tokens": 2,
                    "cache_creation_input_tokens": 0,
                    "cache_creation": {
                        "ephemeral_5m_input_tokens": 99
                    }
                }),
            ),
        ],
    );

    let mut env = base_env(dir.path());
    env.config_dir = Some(cfg.into_os_string());
    let mut provider = Claude::open_claude(move || env.clone());
    let sessions = discover_map(&mut provider);
    let session = &sessions["s-cache"];
    let data = provider.read(session, false, &mut |_| Ok(())).unwrap();

    // Input = (100+200+50) + (50+20) + (60+40) + 10 = 530
    assert_eq!(data.stats.input_tokens(), 530);
    assert_eq!(data.stats.output_tokens(), 32);
    assert_eq!(data.stats.cache_read_tokens(), 200);
    assert_eq!(data.stats.cache_write_tokens(), 110);

    let usage = SessionUsage::from_session_data(&data, &session.model);
    assert_eq!(usage.totals.input_tokens, 530);
    assert_eq!(usage.totals.output_tokens, 32);
    assert_eq!(usage.totals.cache_read_tokens, 200);
    assert_eq!(usage.totals.cache_write_tokens, 110);
    assert_eq!(usage.by_model.len(), 1);
    assert_eq!(usage.by_model["claude-sonnet-4-6"], usage.totals);
}

#[test]
fn advisor_iterations_and_positive_array_usage() {
    assert!(!has_positive_usage_value(&json!({
        "input_tokens": 0,
        "iterations": [{"type": "advisor_message", "input_tokens": 0}]
    })));
    assert!(has_positive_usage_value(&json!({
        "input_tokens": 0,
        "output_tokens": 0,
        "iterations": [{
            "type": "advisor_message",
            "model": "claude-opus-4-6",
            "input_tokens": 25
        }]
    })));

    let dir = tempfile::tempdir().unwrap();
    let cfg = dir.path().join("claude-cfg");
    let session_path = cfg.join("projects/-workspace-demo/s-advisor.jsonl");
    write_jsonl(
        &session_path,
        &[
            user_record("u1", "Review architecture"),
            // Synthetic record whose only positive tokens live in usage.iterations[].
            assistant_record(
                "a-syn",
                "req-syn",
                "<synthetic>",
                None,
                &json!({
                    "input_tokens": 0,
                    "output_tokens": 0,
                    "iterations": [{
                        "type": "advisor_message",
                        "model": "claude-opus-4-6",
                        "input_tokens": 20,
                        "output_tokens": 5
                    }]
                }),
            ),
            // Regular assistant response with both a `message` iteration (must not
            // double-count) and an `advisor_message` iteration using 5m/1h cache tiers.
            assistant_record(
                "a-main",
                "req-main",
                "claude-sonnet-4-6",
                Some("Looks solid."),
                &json!({
                    "input_tokens": 100,
                    "output_tokens": 40,
                    "cache_read_input_tokens": 200,
                    "cache_creation_input_tokens": 50,
                    "iterations": [
                        {
                            "type": "message",
                            "input_tokens": 100,
                            "output_tokens": 40,
                            "cache_read_input_tokens": 200,
                            "cache_creation_input_tokens": 50
                        },
                        {
                            "type": "advisor_message",
                            "model": "claude-opus-4-6",
                            "input_tokens": 500,
                            "output_tokens": 80,
                            "cache_read_input_tokens": 1000,
                            "cache_creation": {
                                "ephemeral_5m_input_tokens": 40,
                                "ephemeral_1h_input_tokens": 20
                            }
                        }
                    ]
                }),
            ),
        ],
    );

    let mut env = base_env(dir.path());
    env.config_dir = Some(cfg.into_os_string());
    let mut provider = Claude::open_claude(move || env.clone());
    let sessions = discover_map(&mut provider);
    let session = &sessions["s-advisor"];
    assert_eq!(session.model, "claude-sonnet-4-6");
    assert_eq!(session.message_count, Some(3));

    let data = provider.read(session, false, &mut |_| Ok(())).unwrap();
    // Sonnet: input 100 + 200 + 50 = 350, output 40, cache_read 200, cache_write 50
    // Opus:   (20) + (500 + 1000 + 60) = 1580, output 5 + 80 = 85, cache_read 1000, cache_write 60
    assert_eq!(data.stats.input_tokens(), 1930);
    assert_eq!(data.stats.output_tokens(), 125);
    assert_eq!(data.stats.cache_read_tokens(), 1200);
    assert_eq!(data.stats.cache_write_tokens(), 110);

    let usage = SessionUsage::from_session_data(&data, &session.model);
    assert_eq!(usage.by_model.len(), 2);
    let sonnet = &usage.by_model["claude-sonnet-4-6"];
    assert_eq!(sonnet.input_tokens, 350);
    assert_eq!(sonnet.output_tokens, 40);
    assert_eq!(sonnet.cache_read_tokens, 200);
    assert_eq!(sonnet.cache_write_tokens, 50);
    assert_eq!(sonnet.total_tokens, 390);

    let opus = &usage.by_model["claude-opus-4-6"];
    assert_eq!(opus.input_tokens, 1580);
    assert_eq!(opus.output_tokens, 85);
    assert_eq!(opus.cache_read_tokens, 1000);
    assert_eq!(opus.cache_write_tokens, 60);
    assert_eq!(opus.total_tokens, 1665);

    assert_eq!(
        sonnet.input_tokens + opus.input_tokens,
        usage.totals.input_tokens
    );
    assert_eq!(
        sonnet.output_tokens + opus.output_tokens,
        usage.totals.output_tokens
    );
    assert_eq!(
        sonnet.total_tokens + opus.total_tokens,
        usage.totals.total_tokens
    );
}

#[test]
fn explicit_config_dir_and_config_dirs_isolate_and_deduplicate() {
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path().join("home");
    // Seed default roots that MUST be ignored when explicit env vars are set.
    write_jsonl(
        &home.join(".claude/projects/-p/default-only.jsonl"),
        &[user_record("u1", "Default home")],
    );
    write_jsonl(
        &home.join(
            "Library/Application Support/Claude/local-agent-mode-sessions/o/w/local_d1/.claude/projects/-p/desk.jsonl",
        ),
        &[user_record("u1", "Desktop session")],
    );

    let explicit_a = dir.path().join("explicit-a");
    let explicit_b_projects = dir.path().join("explicit-b/projects");
    let explicit_ignored = dir.path().join("explicit-ignored");
    write_jsonl(
        &explicit_a.join("projects/-p/only-a.jsonl"),
        &[user_record("u1", "From A")],
    );
    write_jsonl(
        &explicit_a.join("projects/-p/dup.jsonl"),
        &[user_record("u1", "Dup from A")],
    );
    write_jsonl(
        &explicit_b_projects.join("-p/only-b.jsonl"),
        &[user_record("u1", "From B")],
    );
    write_jsonl(
        &explicit_b_projects.join("-p/dup.jsonl"),
        &[user_record("u1", "Dup from B")],
    );
    write_jsonl(
        &explicit_ignored.join("projects/-p/ignored.jsonl"),
        &[user_record("u1", "Ignored when CLAUDE_CONFIG_DIRS set")],
    );

    // 1. CLAUDE_CONFIG_DIR pointing directly to .../projects (no double `/projects`).
    let mut env_projects = base_env(dir.path());
    env_projects.config_dir =
        Some(explicit_b_projects.clone().into_os_string());
    let mut p_projects = Claude::open_claude(move || env_projects.clone());
    let found_b = discover_map(&mut p_projects);
    assert_eq!(
        found_b.keys().cloned().collect::<HashSet<_>>(),
        HashSet::from(["only-b".into(), "dup".into()])
    );
    assert_eq!(
        p_projects.select_source().unwrap(),
        Some(explicit_b_projects.as_path())
    );
    assert_eq!(p_projects.source_root(), explicit_b_projects.as_path());
    assert_eq!(
        p_projects.protected_roots().unwrap(),
        vec![explicit_b_projects.clone()]
    );

    // 2. CLAUDE_CONFIG_DIRS takes precedence over CLAUDE_CONFIG_DIR, supports
    //    both config dir and trailing `/projects`, deduplicates canonical roots
    //    and duplicate session IDs deterministically (first root wins).
    let missing = dir.path().join("missing-root");
    let joined = std::env::join_paths([
        missing.as_path(),
        explicit_a.as_path(),
        explicit_b_projects.as_path(),
        explicit_a.join("projects").as_path(),
    ])
    .unwrap();
    let mut env_dirs = base_env(dir.path());
    env_dirs.config_dirs = Some(joined);
    env_dirs.config_dir = Some(explicit_ignored.into_os_string());
    let mut p_dirs = Claude::open_claude(move || env_dirs.clone());

    let search = p_dirs.search_roots().unwrap();
    // Missing + A + B (duplicate A/projects removed) + fallback = 4 entries.
    assert_eq!(search.len(), 4);
    assert_eq!(search[0], ("CLAUDE_CONFIG_DIRS", missing.join("projects")));
    assert_eq!(
        search[1],
        ("CLAUDE_CONFIG_DIRS", explicit_a.join("projects"))
    );
    assert_eq!(
        search[2],
        ("CLAUDE_CONFIG_DIRS", explicit_b_projects.clone())
    );

    let found_dirs = discover_map(&mut p_dirs);
    assert_eq!(
        found_dirs.keys().cloned().collect::<HashSet<_>>(),
        HashSet::from(["only-a".into(), "only-b".into(), "dup".into()])
    );
    assert_eq!(found_dirs["dup"].title, "Dup from A");
    let lookup_dup = p_dirs.find("dup", &mut |_| Ok(())).unwrap();
    assert_eq!(lookup_dup.session.unwrap().title, "Dup from A");

    // First active root is explicit_a (missing was skipped).
    assert_eq!(p_dirs.select_source().unwrap(), Some(explicit_a.as_path()));
    assert_eq!(p_dirs.source_root(), explicit_a.as_path());
    assert_eq!(
        p_dirs.protected_roots().unwrap(),
        vec![explicit_a, explicit_b_projects]
    );
}

#[test]
fn default_multi_root_siblings_xdg_desktop_sidecars_and_journal_filter() {
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path().join("home");
    let xdg = dir.path().join("xdg-config");

    // Primary ~/.claude + journal.jsonl files that must be excluded.
    write_jsonl(
        &home.join(".claude/projects/-proj/s-primary.jsonl"),
        &[user_record("u1", "Primary session")],
    );
    write_jsonl(
        &home.join(".claude/projects/-proj/journal.jsonl"),
        &[user_record("u1", "Top journal")],
    );
    write_jsonl(
        &home.join(".claude/projects/-proj/s-primary/subagents/journal.jsonl"),
        &[user_record("u1", "Subagent journal")],
    );

    // Sibling ~/.claude-work (plus non-project entries that must be skipped).
    std::fs::write(home.join(".claude.json"), "{}").unwrap();
    std::fs::create_dir_all(home.join(".claude-empty")).unwrap();
    write_jsonl(
        &home.join(".claude-work/projects/-proj/s-sibling.jsonl"),
        &[user_record("u1", "Sibling profile")],
    );

    // XDG config root.
    write_jsonl(
        &xdg.join("claude/projects/-proj/s-xdg.jsonl"),
        &[user_record("u1", "XDG profile")],
    );

    // macOS Desktop Cowork sessions + sidecars.
    let desktop_base = home
        .join("Library/Application Support/Claude/local-agent-mode-sessions");
    let ws = desktop_base.join("org-1/ws-1");
    let desk_ok = ws.join("local_c1/.claude/projects/-proj/cli-1.jsonl");
    write_jsonl(&desk_ok, &[user_record("u1", "Prompt fallback 1")]);
    std::fs::write(
        ws.join("local_c1.json"),
        serde_json::to_vec(&json!({
            "sessionId": "local_c1",
            "cliSessionId": "cli-1",
            "title": "Desktop Cowork Title"
        }))
        .unwrap(),
    )
    .unwrap();

    // Sidecar overrides sessions-index.json summary.
    let desk_over_idx = ws.join("local_c2/.claude/projects/-proj/cli-2.jsonl");
    write_jsonl(&desk_over_idx, &[user_record("u1", "Prompt fallback 2")]);
    std::fs::write(
        desk_over_idx.parent().unwrap().join("sessions-index.json"),
        serde_json::to_vec(&json!({
            "entries": [{"sessionId": "cli-2", "summary": "Index Title"}]
        }))
        .unwrap(),
    )
    .unwrap();
    std::fs::write(
        ws.join("local_c2.json"),
        serde_json::to_vec(&json!({
            "sessionId": "local_c2",
            "cliSessionId": "cli-2",
            "title": "Sidecar Beats Index"
        }))
        .unwrap(),
    )
    .unwrap();

    // Transcript custom-title overrides Desktop sidecar.
    let desk_custom = ws.join("local_c3/.claude/projects/-proj/cli-3.jsonl");
    write_jsonl(
        &desk_custom,
        &[
            user_record("u1", "Prompt fallback 3"),
            json!({"type": "custom-title", "customTitle": "Explicit Custom Title"}),
        ],
    );
    std::fs::write(
        ws.join("local_c3.json"),
        serde_json::to_vec(&json!({
            "sessionId": "local_c3",
            "cliSessionId": "cli-3",
            "title": "Should Lose To Custom"
        }))
        .unwrap(),
    )
    .unwrap();

    // Mismatched cliSessionId -> sidecar ignored.
    let desk_mismatch = ws.join("local_c4/.claude/projects/-proj/cli-4.jsonl");
    write_jsonl(&desk_mismatch, &[user_record("u1", "Prompt Wins Mismatch")]);
    std::fs::write(
        ws.join("local_c4.json"),
        serde_json::to_vec(&json!({
            "sessionId": "local_c4",
            "cliSessionId": "other-cli-id",
            "title": "Wrong Session Sidecar"
        }))
        .unwrap(),
    )
    .unwrap();

    // Beyond MAX_DESKTOP_LOCAL_DEPTH -> not scanned.
    write_jsonl(
        &desktop_base
            .join("a/b/c/d/local_too_deep/.claude/projects/-proj/deep.jsonl"),
        &[user_record("u1", "Too deep")],
    );

    let mut env = base_env(dir.path());
    env.xdg_config_home = Some(xdg.clone().into_os_string());
    let mut provider = Claude::open_claude(move || env.clone());

    let sessions = discover_map(&mut provider);
    assert_eq!(
        sessions.keys().cloned().collect::<HashSet<_>>(),
        HashSet::from([
            "s-primary".into(),
            "s-sibling".into(),
            "s-xdg".into(),
            "cli-1".into(),
            "cli-2".into(),
            "cli-3".into(),
            "cli-4".into(),
        ])
    );
    assert_eq!(sessions["cli-1"].title, "Desktop Cowork Title");
    assert_eq!(sessions["cli-2"].title, "Sidecar Beats Index");
    assert_eq!(sessions["cli-3"].title, "Explicit Custom Title");
    assert_eq!(sessions["cli-4"].title, "Prompt Wins Mismatch");

    // `find()` resolves sessions across sibling, XDG, and Desktop roots.
    for id in ["s-sibling", "s-xdg", "cli-1"] {
        let lookup = provider.find(id, &mut |_| Ok(())).unwrap();
        assert_eq!(lookup.session.unwrap().id, id);
    }

    // `change_sources()` includes the adjacent `local_<id>.json` sidecar.
    let desk_sources = provider.change_sources(&sessions["cli-1"]);
    assert_eq!(desk_sources, vec![desk_ok, ws.join("local_c1.json")]);
    let normal_sources = provider.change_sources(&sessions["s-primary"]);
    assert_eq!(normal_sources.len(), 1);

    // `protected_roots()` includes all active roots + Desktop container.
    let protected = provider.protected_roots().unwrap();
    assert!(protected.contains(&home.join(".claude")));
    assert!(protected.contains(&home.join(".claude-work")));
    assert!(protected.contains(&xdg.join("claude")));
    assert!(protected.contains(&desktop_base));
}

#[test]
fn secondary_root_sets_source_root_and_fallback_only_when_empty() {
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path().join("home");
    let fallback = dir.path().join("fallback-claudecode");

    // Relative XDG_CONFIG_HOME is ignored -> falls back to ~/.config/claude/projects.
    write_jsonl(
        &home.join(".config/claude/projects/-proj/s-xdg-default.jsonl"),
        &[user_record("u1", "From dot config")],
    );
    write_jsonl(
        &fallback.join("-proj/s-fallback.jsonl"),
        &[user_record(
            "u1",
            "Should not be used when secondary exists",
        )],
    );

    let mut env = base_env(dir.path());
    env.xdg_config_home = Some(OsString::from("relative/xdg"));
    let mut provider = Claude::open_claude(move || env.clone());
    let sessions = discover_map(&mut provider);
    assert_eq!(
        sessions.keys().cloned().collect::<HashSet<_>>(),
        HashSet::from(["s-xdg-default".into()])
    );
    let expected_owner = home.join(".config/claude");
    assert_eq!(
        provider.select_source().unwrap(),
        Some(expected_owner.as_path())
    );
    assert_eq!(provider.source_root(), expected_owner.as_path());

    // When NO default root exists, local dev fallback activates cleanly.
    std::fs::remove_dir_all(home.join(".config")).unwrap();
    let sessions_fb = discover_map(&mut provider);
    assert_eq!(
        sessions_fb.keys().cloned().collect::<HashSet<_>>(),
        HashSet::from(["s-fallback".into()])
    );
    assert_eq!(provider.select_source().unwrap(), Some(fallback.as_path()));
    assert_eq!(provider.source_root(), fallback.as_path());
}

#[test]
fn subagents_dir_children_map_is_scanned_once_per_directory() {
    let dir = tempfile::tempdir().unwrap();
    let cfg = dir.path().join("claude-cfg");
    let project = cfg.join("projects/-work");
    let parent_path = project.join("parent-1.jsonl");
    write_jsonl(
        &parent_path,
        &[
            user_record("u1", "Launch agents"),
            json!({
                "type": "assistant",
                "uuid": "a1",
                "requestId": "req-1",
                "timestamp": STAMP,
                "cwd": "/work",
                "message": {
                    "role": "assistant",
                    "model": "claude-sonnet-4-6",
                    "content": [
                        {"type": "tool_use", "id": "tool-0", "name": "Task", "input": {}},
                        {"type": "tool_use", "id": "tool-1", "name": "Task", "input": {}}
                    ]
                }
            }),
        ],
    );
    let sub_dir = project.join("parent-1/subagents");
    for i in 0..4usize {
        let sub_path = sub_dir.join(format!("agent-sub-{i}.jsonl"));
        write_jsonl(&sub_path, &[user_record("su", &format!("Subtask {i}"))]);
        std::fs::write(
            sub_dir.join(format!("agent-sub-{i}.meta.json")),
            json!({
                "agentId": format!("sub-{i}"),
                "toolUseId": format!("tool-{i}"),
                "name": format!("Worker {i}")
            })
            .to_string(),
        )
        .unwrap();
    }

    let mut env = base_env(dir.path());
    env.config_dir = Some(cfg.into_os_string());
    let mut provider = Claude::open_claude(move || env.clone());
    let sessions = discover_map(&mut provider);
    assert_eq!(sessions.len(), 5);

    let parent_data = provider
        .read(&sessions["parent-1"], false, &mut |_| Ok(()))
        .unwrap();
    let sub_ids: Vec<_> = parent_data.messages[1]
        .parts
        .iter()
        .filter_map(|p| match p {
            crate::session::Part::Tool(t) => t.subagent_id.clone(),
            _ => None,
        })
        .collect();
    assert_eq!(sub_ids, vec!["sub-0", "sub-1"]);

    for i in 0..4usize {
        let _ = provider
            .read(&sessions[&format!("sub-{i}")], false, &mut |_| Ok(()))
            .unwrap();
    }
    assert_eq!(
        provider
            .children_scans
            .load(std::sync::atomic::Ordering::Relaxed),
        1
    );
}

#[test]
fn scan_counts_user_visibility_after_prompt_window_without_changing_counts() {
    let dir = tempfile::tempdir().unwrap();
    let cfg = dir.path().join("claude-cfg");
    let path = cfg.join("projects/-work/s-many.jsonl");
    let mut records = Vec::new();
    records.push(user_record("u0", "First prompt title"));
    for i in 1..25usize {
        records
            .push(user_record(&format!("u{i}"), &format!("Prompt line {i}")));
    }
    records.push(user_record(
        "u-tag-only",
        "<system-reminder>invisible</system-reminder>",
    ));
    records.push(json!({
        "type": "user",
        "uuid": "u-arr-tag-only",
        "timestamp": STAMP,
        "cwd": "/work",
        "message": {
            "role": "user",
            "content": [
                {"type": "text", "text": "<system-reminder>"},
                {"type": "text", "text": "hidden</system-reminder>"}
            ]
        }
    }));
    records.push(json!({
        "type": "user",
        "uuid": "u-arr-vis",
        "timestamp": STAMP,
        "cwd": "/work",
        "message": {
            "role": "user",
            "content": [
                {"type": "text", "text": "<system-reminder>skip</system-reminder>"},
                {"type": "text", "text": "visible tail"}
            ]
        }
    }));
    write_jsonl(&path, &records);

    let mut env = base_env(dir.path());
    env.config_dir = Some(cfg.into_os_string());
    let mut provider = Claude::open_claude(move || env.clone());
    let sessions = discover_map(&mut provider);
    let session = &sessions["s-many"];
    assert_eq!(session.title, "First prompt title");
    assert_eq!(session.message_count, Some(26));
}

#[test]
fn read_usages_bulk_matches_full_read_for_multi_model_and_advisor_iterations() {
    let dir = tempfile::tempdir().unwrap();
    let cfg = dir.path().join("claude-cfg");
    let path = cfg.join("projects/-work/s-bulk.jsonl");
    write_jsonl(
        &path,
        &[
            user_record("u1", "Analyze code"),
            assistant_record(
                "a1-part1",
                "req-1",
                "claude-sonnet-4-6",
                Some("Thinking..."),
                &json!({
                    "input_tokens": 100,
                    "output_tokens": 10,
                    "cache_read_input_tokens": 50,
                    "cache_creation": {
                        "ephemeral_5m_input_tokens": 20,
                        "ephemeral_1h_input_tokens": 10
                    }
                }),
            ),
            // Same requestId updates usage (deduplicated).
            assistant_record(
                "a1-part2",
                "req-1",
                "claude-sonnet-4-6",
                Some("Done part 1"),
                &json!({
                    "input_tokens": 100,
                    "output_tokens": 40,
                    "cache_read_input_tokens": 200,
                    "cache_creation": {
                        "ephemeral_5m_input_tokens": 30,
                        "ephemeral_1h_input_tokens": 20
                    },
                    "iterations": [
                        {
                            "type": "advisor_message",
                            "model": "claude-opus-4-6",
                            "input_tokens": 500,
                            "output_tokens": 80,
                            "cache_read_input_tokens": 1000,
                            "cache_creation_input_tokens": 60
                        }
                    ]
                }),
            ),
            assistant_record(
                "a-syn",
                "req-syn",
                "<synthetic>",
                None,
                &json!({"input_tokens": 0, "output_tokens": 0}),
            ),
            assistant_record(
                "a2",
                "req-2",
                "claude-haiku-4-5",
                Some("Summary"),
                &json!({
                    "input_tokens": 50,
                    "output_tokens": 15,
                    "cache_read_input_tokens": 25,
                    "cache_creation_input_tokens": 5
                }),
            ),
        ],
    );
    let mut env = base_env(dir.path());
    env.config_dir = Some(cfg.into_os_string());
    let mut provider = Claude::open_claude(move || env.clone());
    let sessions = discover_map(&mut provider);
    let session = &sessions["s-bulk"];
    let bulk = provider
        .read_usages_bulk(&[session], false, &mut |_| Ok(()))
        .unwrap()
        .pop()
        .unwrap()
        .unwrap();
    let full = provider.read(session, false, &mut |_| Ok(())).unwrap();
    let expected = SessionUsage::from_session_data(&full, &session.model);
    assert_eq!(bulk.totals.input_tokens, expected.totals.input_tokens);
    assert_eq!(bulk.totals.output_tokens, expected.totals.output_tokens);
    assert_eq!(
        bulk.totals.cache_read_tokens,
        expected.totals.cache_read_tokens
    );
    assert_eq!(
        bulk.totals.cache_write_tokens,
        expected.totals.cache_write_tokens
    );
    assert_eq!(bulk.totals.total_tokens, expected.totals.total_tokens);
    assert_eq!(bulk.by_model, expected.by_model);
}
