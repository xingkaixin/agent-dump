"""Query/Search and maintenance contracts over isolated, synthetic sources."""

from contextlib import closing
import json
import sqlite3
from urllib.parse import quote

from cli_fixture import IDENTITY, STAMP, header, message, record, write_jsonl
import pytest
import sqlite_fixture


@pytest.mark.parametrize(
    ("query", "reason"),
    [
        ("provider:missing", "unknown agent name: missing"),
        ("limit:0", "limit must be a positive integer"),
        ("role:user unknown:x", "unknown query field: unknown"),
        ("has:bogus", "unknown has filter: bogus (expected error or subagent)"),
        ("has:error,bogus", "unknown has filter: bogus (expected error or subagent)"),
        ("has:", "has filter cannot be empty"),
        ("file:", "file filter cannot be empty"),
        ("model:", "model filter cannot be empty"),
        ("model:,", "model filter cannot be empty"),
    ],
)
def test_query_diagnostics_never_broaden_scope(cli, query, reason):
    result = cli.run("--list", "-query", query, "--lang", "en")
    assert result.returncode == 1, result.stdout + result.stderr
    assert not result.stderr
    assert result.stdout.startswith(f"Diagnostic\nSummary: Invalid query expression.\nDetails:\n  - {reason}\n")


def test_query_has_filter_diagnostic_localized_zh(cli):
    result = cli.run("--list", "-q", "has:error,bogus", "--lang", "zh")
    assert result.returncode == 1, result.stdout + result.stderr
    assert "未知 has 过滤项: bogus（仅支持 error 或 subagent）" in result.stdout


def test_cold_path_search_retains_global_scores_and_evidence(cli):
    cli.write([header(), message("user", "payload 中文 quartz")])
    before = cli.fixtures.source_manifest(cli.root)
    args = ["--search", "payload", "--days", "36500", "--json"]

    scoped = cli.run(*args, "--query", "path:/project")
    full = cli.run(*args)

    assert scoped.returncode == full.returncode == 0, (scoped.stderr, full.stderr)
    selected = json.loads(scoped.stdout)
    all_matches = json.loads(full.stdout)
    assert selected["status"] == all_matches["status"] == "ok"
    assert len(all_matches["data"]) > 1
    assert selected["data"] == [item for item in all_matches["data"] if item["uri"] == f"codex://{IDENTITY}"]
    assert len(selected["data"]) == 1
    assert cli.fixtures.source_manifest(cli.root) == before


def test_database_message_changes_refresh_search_without_session_timestamp_changes(cli):
    database = cli.root / "sources/opencode.db"
    args = ["--query", "provider:opencode", "--days", "36500", "--json"]
    with closing(sqlite3.connect(database)) as writer:
        writer.execute("PRAGMA journal_mode=WAL")
        writer.execute("PRAGMA wal_autocheckpoint=0")
        writer.execute("PRAGMA wal_checkpoint(TRUNCATE)")
        initial = cli.run("--search", "delta-wal", *args)
        assert initial.returncode == 0, initial.stderr
        assert json.loads(initial.stdout)["data"] == []
        times = writer.execute("SELECT id, time_created, time_updated FROM session_v2 ORDER BY id").fetchall()
        before_database = database.read_bytes()
        writer.execute(
            "UPDATE session_message SET data = ? WHERE id = ?",
            (json.dumps({"text": "delta-wal 新增正文"}), "ses_bench_000000_0"),
        )
        writer.commit()
        assert writer.execute("SELECT id, time_created, time_updated FROM session_v2 ORDER BY id").fetchall() == times
        assert database.read_bytes() == before_database
        durable = {
            path: path.read_bytes()
            for path in database.parent.rglob("*")
            if path.is_file() and not path.name.endswith("-shm")
        }

        for keyword in ["delta-wal", "新增正文"]:
            result = cli.run("--search", keyword, *args)
            assert result.returncode == 0, result.stderr
            payload = json.loads(result.stdout)
            assert payload["status"] == "ok"
            assert [item["uri"] for item in payload["data"]] == ["opencode://ses_bench_000000"]
        assert all(path.read_bytes() == contents for path, contents in durable.items())


def test_index_failure_falls_back_to_logical_transcript(cli):
    cli.write([header(), message("user", "fallback-needle")])
    cache = cli.root / "cache" / "agent-dump"
    cache.mkdir(parents=True, exist_ok=True)
    (cache / "search-index.db").write_bytes(b"invalid sqlite database")
    before = cli.fixtures.source_manifest(cli.root)
    result = cli.run("--search", "fallback-needle", "-q", "provider:codex", "-days", "36500", "--lang", "en")
    assert result.returncode == 0, result.stdout + result.stderr
    assert f"codex://{IDENTITY}" in result.stdout
    assert result.stderr.startswith("⚠️  The Codex search index is unusable (DatabaseError: file is not a database")
    assert result.stderr.endswith("falling back to a file scan. Run `agent-dump --reindex` to rebuild it.\n")
    assert cli.fixtures.source_manifest(cli.root) == before


def test_index_location_cannot_write_inside_provider_source(cli):
    cli.environment["XDG_CACHE_HOME"] = str(cli.root / "sources" / "codex")
    before = cli.fixtures.source_manifest(cli.root)
    result = cli.run("--search", "benchmark", "-q", "provider:codex", "-days", "36500", "--lang", "en")
    assert result.returncode == 0
    assert "falling back to a file scan" in result.stderr
    assert cli.fixtures.source_manifest(cli.root) == before
    assert not (cli.root / "sources" / "codex" / "agent-dump").exists()


@pytest.mark.parametrize("keyword", ["timeout auth", "auth missing"])
def test_query_keyword_uses_search_terms(cli, keyword):
    cli.write([header(), message("user", "Auth retry timeout 认证")])
    uris = []
    for args in (
        ["--list", "-q", f"{keyword} provider:codex"],
        [f"agents:///project?q={quote(keyword)}&providers=codex"],
        ["--search", keyword, "-q", "provider:codex"],
    ):
        result = cli.run(*args, "--days", "36500", "--json")
        assert result.returncode == 0, result.stderr
        uris.append([session["uri"] for session in json.loads(result.stdout)["data"]])
    expected = [] if "missing" in keyword else [f"codex://{IDENTITY}"]
    assert uris == [expected] * 3


def test_tool_error_without_output_is_searchable_and_locatable(cli):
    database = cli.root / "sources/opencode.db"
    needle = "tool-error-only-needle"
    with closing(sqlite3.connect(database)) as writer:
        writer.execute(
            "UPDATE session_message SET data = ? WHERE id = ?",
            (
                json.dumps(
                    {
                        "content": [
                            {
                                "type": "tool",
                                "id": "call_err",
                                "name": "read",
                                "state": {
                                    "status": "error",
                                    "input": {"filePath": "/repo/missing.ts"},
                                    "error": needle,
                                },
                            }
                        ]
                    }
                ),
                "ses_bench_000000_1",
            ),
        )
        writer.commit()

    scoped = ["--query", "provider:opencode", "--days", "36500", "--json"]
    listed = cli.run("--list", "-q", f"{needle} provider:opencode", "--days", "36500", "--json")
    searched = cli.run("--search", needle, *scoped)
    located = cli.run("--search", needle, "--locate", *scoped)
    assert listed.returncode == searched.returncode == located.returncode == 0, (
        listed.stderr,
        searched.stderr,
        located.stderr,
    )

    assert [item["uri"] for item in json.loads(listed.stdout)["data"]] == ["opencode://ses_bench_000000"]
    search_hits = json.loads(searched.stdout)["data"]
    assert len(search_hits) == 1
    assert search_hits[0]["uri"] == "opencode://ses_bench_000000"
    assert needle in search_hits[0]["snippet"]
    locate_hits = json.loads(located.stdout)["data"]
    assert len(locate_hits) == 1
    assert locate_hits[0]["locations"][0]["position"] == 2
    assert needle in locate_hits[0]["locations"][0]["snippet"]


def _turn_context(model: str) -> dict:
    return {
        "type": "turn_context",
        "timestamp": STAMP,
        "payload": {"model": model},
    }


def _codex_tool_call(call_id: str, name: str, arguments: str) -> dict:
    return record("function_call", call_id=call_id, name=name, arguments=arguments)


def _codex_tool_output(call_id: str, output: str) -> dict:
    return record("function_call_output", call_id=call_id, output=output)


def test_structured_facets_index_fallback_uri_and_collect_handoff_parity(cli):
    second_id = "019c213e-c251-73a3-af66-000000000101"
    third_id = "019c213e-c251-73a3-af66-000000000102"
    session_dir = cli.source.parent

    # Session 1 (in cli.root): model gpt-5-codex, tool error, touches src\auth\login.rs.
    cli.write(
        [
            header(IDENTITY, cwd=str(cli.root)),
            _turn_context("gpt-5-codex"),
            message("user", "shared-facet-token investigate auth"),
            _codex_tool_call(
                "call_1",
                "exec_command",
                json.dumps({"file_path": "C:\\Repo\\src\\Auth\\Login.rs", "command": "false"}),
            ),
            _codex_tool_output("call_1", "Script failed\nWall time 0.1s\nOutput:\npermission denied"),
        ]
    )
    # Session 2 (in /other/repo): model claude-sonnet-4, clean tool call, touches docs/guide.md.
    write_jsonl(
        session_dir / f"rollout-{second_id}.jsonl",
        [
            header(second_id, cwd="/other/repo"),
            _turn_context("claude-sonnet-4"),
            message("user", "shared-facet-token update docs"),
            _codex_tool_call("call_2", "read", json.dumps({"path": "docs/guide.md"})),
            _codex_tool_output("call_2", "ok"),
        ],
    )
    # Session 3 (in /other/repo): subagent child linked via Codex spawn_agent.
    child_id = "019c213e-c251-73a3-af66-000000000199"
    write_jsonl(
        session_dir / f"rollout-{third_id}.jsonl",
        [
            header(third_id, cwd="/other/repo"),
            _turn_context("o3-mini"),
            message("user", "shared-facet-token delegate work"),
            _codex_tool_call("spawn_1", "spawn_agent", json.dumps({"message": "check cargo"})),
            _codex_tool_output("spawn_1", json.dumps({"agent_id": child_id, "nickname": "worker"})),
        ],
    )
    write_jsonl(
        session_dir / f"rollout-{child_id}.jsonl",
        [
            header(
                child_id,
                cwd="/other/repo",
                source={"subagent": {"thread_spawn": {"parent_thread_id": third_id, "depth": 1}}},
            ),
            message("assistant", "subagent reply"),
        ],
    )

    cases = [
        ("provider:codex file:src/auth/login.rs", [f"codex://{IDENTITY}"]),
        ("provider:codex file:'src\\AUTH\\login.rs'", [f"codex://{IDENTITY}"]),
        ("provider:codex file:login.rs,guide.md", [f"codex://{IDENTITY}", f"codex://{second_id}"]),
        ("provider:codex file:login.rs file:guide.md", [f"codex://{IDENTITY}", f"codex://{second_id}"]),
        ("provider:codex has:error", [f"codex://{IDENTITY}"]),
        ("provider:codex has:subagent", [f"codex://{third_id}"]),
        ("provider:codex has:error has:subagent", []),
        ("provider:codex model:gpt-5", [f"codex://{IDENTITY}"]),
        ("provider:codex model:sonnet,o3", [f"codex://{second_id}", f"codex://{third_id}"]),
        ("provider:codex file:login.rs has:error model:codex", [f"codex://{IDENTITY}"]),
    ]

    def run_all() -> dict[str, list[str]]:
        results = {}
        for query, _ in cases:
            res = cli.run("--list", "-q", query, "--days", "36500", "--json")
            assert res.returncode == 0, (query, res.stderr)
            results[query] = sorted(item["uri"] for item in json.loads(res.stdout)["data"])
        return results

    indexed_results = run_all()
    for query, expected in cases:
        assert indexed_results[query] == sorted(expected), query

    # Search with structured facets (indexed)
    search_res = cli.run(
        "--search",
        "shared-facet-token",
        "-q",
        "provider:codex file:login.rs has:error model:gpt-5",
        "--days",
        "36500",
        "--json",
    )
    assert search_res.returncode == 0, search_res.stderr
    assert [item["uri"] for item in json.loads(search_res.stdout)["data"]] == [f"codex://{IDENTITY}"]

    # agents:// URI with structured facets
    uri_res = cli.run(
        f"agents://{cli.root}?q=shared-facet-token&providers=codex&file=login.rs&model=gpt-5&has=error",
        "--days",
        "36500",
        "--json",
    )
    assert uri_res.returncode == 0, uri_res.stderr
    assert [item["uri"] for item in json.loads(uri_res.stdout)["data"]] == [f"codex://{IDENTITY}"]

    # Corrupt index and verify fallback produces identical results across all cases.
    cache_db = cli.root / "cache" / "agent-dump" / "search-index.db"
    cache_db.parent.mkdir(parents=True, exist_ok=True)
    cache_db.write_bytes(b"corrupted sqlite database")
    fallback_results = run_all()
    assert fallback_results == indexed_results

    # --here works on list, search, stats, and collect --emit-prompt
    here_list = cli.run("list", "--here", "-q", "provider:codex", "--days", "36500", "--json")
    assert here_list.returncode == 0, here_list.stderr
    assert [item["uri"] for item in json.loads(here_list.stdout)["data"]] == [f"codex://{IDENTITY}"]

    here_search = cli.run("search", "shared-facet-token", "--here", "-q", "provider:codex", "--days", "36500", "--json")
    assert here_search.returncode == 0, here_search.stderr
    assert [item["uri"] for item in json.loads(here_search.stdout)["data"]] == [f"codex://{IDENTITY}"]

    here_stats = cli.run("stats", "--here", "-q", "provider:codex", "--days", "36500", "--json")
    assert here_stats.returncode == 0, here_stats.stderr
    assert json.loads(here_stats.stdout)["data"]["total"]["sessions"] == 1

    collect_prompt = cli.run(
        "collect",
        "--since",
        "2026-01-15",
        "--until",
        "2026-01-15",
        "--here",
        "-q",
        "provider:codex file:login.rs model:gpt-5 has:error",
        "--emit-prompt",
    )
    assert collect_prompt.returncode == 0, collect_prompt.stderr
    envelopes = [
        json.loads(line) for line in collect_prompt.stdout.splitlines() if line.startswith('{"untrusted_data"')
    ]
    task = json.loads(envelopes[0]["content"])
    assert task["session_count"] == 1
    assert task["query"] == {
        "providers": ["codex"],
        "path": str(cli.root.resolve()),
        "roles": None,
        "keyword": None,
        "limit": None,
        "files": ["login.rs"],
        "models": ["gpt-5"],
        "has": ["error"],
    }


@pytest.mark.parametrize(
    ("args", "lang", "stream", "needle"),
    [
        (["list", "--here", "-q", "path:/tmp"], "en", "stdout", "--here cannot be combined with path:/cwd: in --query"),
        (["list", "--here", "-q", "cwd:."], "zh", "stdout", "--here 不能与 --query 中的 path:/cwd: 同时使用"),
        (["list", "--here", "agents://."], "en", "stdout", "--here cannot be combined with an agents:// query URI"),
        (["list", "--here", "agents://.", "--json"], "zh", "stderr", "--here 不能与 agents:// 查询 URI 同时使用"),
        (
            ["stats", "--here", "agents:///other/repo"],
            "en",
            "stdout",
            "--here cannot be combined with an agents:// query URI",
        ),
        (["--providers", "--here"], "en", "stderr", "--here cannot be used with --providers"),
        (["--reindex", "--here"], "en", "stderr", "--here cannot be used with --reindex"),
        ([f"codex://{IDENTITY}", "--here"], "en", "stderr", "--here cannot be used with session URI export"),
        ([f"codex://{IDENTITY}", "--read", "--here"], "en", "stderr", "--read cannot be used with --here."),
        (
            ["--collect", "--verify-manifest", "manifest.txt", "--here"],
            "en",
            "stdout",
            "❌ --verify-manifest cannot be used with --here.",
        ),
    ],
)
def test_here_conflicts_fail_cleanly(cli, args, lang, stream, needle):
    result = cli.run(*args, "--lang", lang)
    assert result.returncode == 1, result.stdout + result.stderr
    assert needle in getattr(result, stream)
    assert not (result.stderr if stream == "stdout" else result.stdout)


def test_legacy_opencode_summary_files_match_file_not_subagent(cli):
    sqlite_fixture.create_legacy(cli)

    by_file = cli.run("list", "-q", "provider:opencode file:first.py", "--days", "36500", "--json")
    assert by_file.returncode == 0, by_file.stderr
    assert [item["uri"] for item in json.loads(by_file.stdout)["data"]] == ["opencode://ses_old"]

    by_subagent = cli.run("list", "-q", "provider:opencode has:subagent", "--days", "36500", "--json")
    assert by_subagent.returncode == 0, by_subagent.stderr
    assert json.loads(by_subagent.stdout)["data"] == []


def test_codex_exec_command_nonzero_exit_matches_has_error(cli):
    codex_dir = cli.root / "sources" / "codex" / "sessions"
    codex_id = "019a0000-0000-7000-8000-000000000099"
    write_jsonl(
        codex_dir / "rollout-2026-01-15T10-00-00-exec-fail.jsonl",
        [
            header(codex_id),
            message("user", "run cargo test"),
            record(
                "function_call",
                name="exec_command",
                call_id="call-exec-1",
                arguments=json.dumps({"cmd": "cargo test"}),
            ),
            record(
                "function_call_output",
                call_id="call-exec-1",
                output="Chunk ID: c1\nWall time: 0.2s\nProcess exited with code 1\nOutput:\ntest failed",
            ),
        ],
    )
    res = cli.run("list", "-q", "provider:codex has:error", "--days", "36500", "--json")
    assert res.returncode == 0, res.stderr
    assert f"codex://{codex_id}" in [item["uri"] for item in json.loads(res.stdout)["data"]]

    stdin_id = "019a0000-0000-7000-8000-00000000009a"
    write_jsonl(
        codex_dir / "rollout-2026-01-15T10-05-00-write-stdin-fail.jsonl",
        [
            header(stdin_id),
            message("user", "poll background build"),
            record(
                "function_call",
                name="write_stdin",
                namespace="functions",
                call_id="call-stdin-1",
                arguments=json.dumps({"session_id": 1, "chars": ""}),
            ),
            record(
                "function_call_output",
                call_id="call-stdin-1",
                output="Chunk ID: c2\nWall time: 0.3s\nProcess exited with code 1\nFinal output:\nbuild failed",
            ),
        ],
    )
    stdin_res = cli.run("list", "-q", "provider:codex has:error", "--days", "36500", "--json")
    assert stdin_res.returncode == 0, stdin_res.stderr
    assert f"codex://{stdin_id}" in [item["uri"] for item in json.loads(stdin_res.stdout)["data"]]
