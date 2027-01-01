"""Integration tests for `agent-dump stats` token/cost rollups, --group-by, and SQLite usage cache."""

from datetime import datetime
import json
import os
from pathlib import Path
import sqlite3
from typing import Any

from cli_fixture import CliFixture, header, message, write_jsonl
from opencode_fixtures import create_opencode_v2_db
import pytest
from test_claude import create as create_claude, event as claude_event
from test_pi import create as create_pi, message as pi_message

OPENCODE_TS_MS = 1768478400_000  # 2026-01-15T12:00:00Z
PI_TS = "2026-01-16T15:30:00+00:00"
CLAUDE_TS = "2026-02-03T09:15:00+00:00"
CODEX_TS = "2026-01-15T12:00:00+00:00"


def _local_buckets(iso_stamp: str) -> tuple[str, str, str]:
    dt = datetime.fromisoformat(iso_stamp).astimezone()
    day = dt.strftime("%Y-%m-%d")
    iso = dt.isocalendar()
    week = f"{iso.year:04d}-W{iso.week:02d}"
    month = dt.strftime("%Y-%m")
    return day, week, month


def _setup_mixed_providers(cli: CliFixture) -> dict[str, Any]:
    """Populate isolated OpenCode v2 (costed), Pi (costed, multi-model), Claude (unpriced), and Codex (unpriced)."""
    # 1. OpenCode v2 (costed: session_v2 has cost=0.5, tokens_input=100, tokens_output=20;
    #    assistant message has model=gpt-5, cost=0.25, input=40, output=10, cache_read=8)
    opencode_db = cli.root / "sources" / "opencode" / "opencode.db"
    create_opencode_v2_db(opencode_db, OPENCODE_TS_MS)
    cli.environment["OPENCODE_DB"] = str(opencode_db)

    # 2. Pi (costed, multi-model session: two models in one session)
    pi_id = "019c213e-c251-73a3-af66-000000000101"
    pi_sessions = cli.root / "sources" / "pi" / "agent" / "sessions"
    pi_path = create_pi(
        pi_sessions,
        pi_id,
        [
            {
                **pi_message("user", "Compare two models", identity="u1"),
                "timestamp": PI_TS,
            },
            {
                **pi_message(
                    "assistant",
                    [{"type": "text", "text": "Draft from model A"}],
                    identity="a1",
                    parent="u1",
                    model="claude-sonnet-4",
                    usage={
                        "input": 200,
                        "output": 50,
                        "cacheRead": 100,
                        "cacheWrite": 20,
                        "totalTokens": 370,
                        "cost": {"total": 0.015},
                    },
                ),
                "timestamp": PI_TS,
            },
            {
                **pi_message(
                    "assistant",
                    [{"type": "text", "text": "Final from model B"}],
                    identity="a2",
                    parent="a1",
                    model="gpt-5.4",
                    usage={
                        "input": 300,
                        "output": 80,
                        "cacheRead": 0,
                        "cacheWrite": 0,
                        "totalTokens": 380,
                        "cost": {"total": 0.035},
                    },
                ),
                "timestamp": PI_TS,
            },
        ],
        name=f"2026-01-16T15-30-00-000Z_{pi_id}",
    )
    # Fix header timestamp in Pi session so created_at matches PI_TS
    lines = pi_path.read_text(encoding="utf-8").splitlines()
    hdr = json.loads(lines[0])
    hdr["timestamp"] = PI_TS
    lines[0] = json.dumps(hdr)
    pi_path.write_text("\n".join(lines) + "\n", encoding="utf-8")

    # 3. Claude Code (unpriced, with cache tokens)
    claude_id = "019c213e-c251-73a3-af66-000000000202"
    claude_path = create_claude(
        cli,
        [
            claude_event("user", "Explain usage stats", identity="u1", timestamp=CLAUDE_TS, cwd="/workspace/claude"),
            {
                **claude_event(
                    "assistant",
                    [{"type": "text", "text": "Here is the breakdown."}],
                    identity="a1",
                    timestamp=CLAUDE_TS,
                    cwd="/workspace/claude",
                ),
                "message": {
                    "role": "assistant",
                    "model": "claude-opus-4-1",
                    "content": [{"type": "text", "text": "Here is the breakdown."}],
                    "usage": {
                        "input_tokens": 1200,
                        "output_tokens": 300,
                        "cache_read_input_tokens": 400,
                        "cache_creation_input_tokens": 50,
                    },
                },
            },
        ],
        identity=claude_id,
    )
    claude_epoch = datetime.fromisoformat(CLAUDE_TS).timestamp()
    os.utime(claude_path, (claude_epoch, claude_epoch))

    # 4. Codex (unpriced, no model recorded -> fallback to "unknown")
    codex_id = "019c213e-c251-73a3-af66-000000000303"
    codex_path = write_jsonl(
        cli.root / "sources" / "codex" / "sessions" / "2026" / "01" / "15" / f"rollout-2026-01-15-{codex_id}.jsonl",
        [
            header(codex_id, timestamp=CODEX_TS, cwd="/workspace/codex"),
            message("user", "Quick codex check", stamp=CODEX_TS),
            {
                "type": "event_msg",
                "timestamp": CODEX_TS,
                "payload": {
                    "type": "token_count",
                    "info": {
                        "total_token_usage": {
                            "input_tokens": 500,
                            "cached_input_tokens": 100,
                            "output_tokens": 150,
                            "total_tokens": 650,
                        }
                    },
                },
            },
            message("assistant", "All good", stamp=CODEX_TS),
        ],
    )

    return {
        "opencode_db": opencode_db,
        "pi_id": pi_id,
        "pi_path": pi_path,
        "claude_id": claude_id,
        "claude_path": claude_path,
        "codex_id": codex_id,
        "codex_path": codex_path,
    }


def _run_stats_json(cli: CliFixture, *args: str) -> dict[str, Any]:
    completed = cli.run("stats", "--json", "-d", "36500", "--lang", "en", *args)
    assert completed.returncode == 0, completed.stdout + completed.stderr
    return json.loads(completed.stdout)


def test_stats_default_provider_json_and_localized_text(cli: CliFixture) -> None:
    _setup_mixed_providers(cli)
    before = cli.fixtures.source_manifest(cli.root)

    # Scoped to the four providers we set up (excluding any baseline smoke sessions by querying specific providers)
    doc = _run_stats_json(cli, "-q", "provider:opencode,pi,claude")
    assert doc["schema_version"] == 1
    assert doc["kind"] == "stats"
    assert doc["status"] == "ok"

    data = doc["data"]
    assert data["group_by"] == "provider"
    # Backward-compatible keys remain present
    assert set(data["by_time"]) == {
        "today",
        "yesterday",
        "previous_2_to_7_days",
        "previous_8_to_30_days",
        "older",
    }
    assert data["total"]["sessions"] >= 3
    assert data["total"]["priced_sessions"] >= 2
    assert data["total"]["unpriced_sessions"] >= 1

    groups = {row["key"]: row for row in data["groups"]}
    # Pi: 1 session, priced, cost = 0.015 + 0.035 = 0.05;
    # Pi normalizes tokens_in as input + cacheRead + cacheWrite (320 + 300 = 620), output=130, total=750
    pi_row = groups["pi"]
    assert pi_row["priced_sessions"] == 1
    assert pi_row["unpriced_sessions"] == 0
    assert pi_row["input_tokens"] == 620
    assert pi_row["output_tokens"] == 130
    assert pi_row["cache_read_tokens"] == 100
    assert pi_row["cache_write_tokens"] == 20
    assert pi_row["total_tokens"] == 750
    assert pi_row["recorded_cost_usd"] == pytest.approx(0.05)

    # OpenCode v2: 1 session, priced, cost = 0.5
    oc_row = groups["opencode"]
    assert oc_row["priced_sessions"] == 1
    assert oc_row["unpriced_sessions"] == 0
    assert oc_row["recorded_cost_usd"] == pytest.approx(0.5)

    # Claude Code: unpriced! Cost must NEVER be estimated (null in JSON).
    claude_row = groups["claudecode"]
    assert claude_row["priced_sessions"] == 0
    assert claude_row["unpriced_sessions"] >= 1
    assert claude_row["recorded_cost_usd"] is None
    assert claude_row["input_tokens"] >= 1200
    assert claude_row["output_tokens"] >= 300
    assert claude_row["cache_read_tokens"] >= 400
    assert claude_row["cache_write_tokens"] >= 50

    # English text output
    en = cli.run("stats", "-d", "36500", "-q", "provider:opencode,pi,claude", "--lang", "en")
    assert en.returncode == 0, en.stderr
    assert "By Agent" in en.stdout
    assert "Recorded Cost" in en.stdout
    assert "$0.5500" in en.stdout
    assert "1 unpriced sessions" in en.stdout

    # Chinese text output
    zh = cli.run("stats", "-d", "36500", "-q", "provider:opencode,pi,claude", "--lang", "zh")
    assert zh.returncode == 0, zh.stderr
    assert "按 Agent" in zh.stdout
    assert "已记录费用" in zh.stdout
    assert "$0.5500" in zh.stdout
    assert "无费用记录" in zh.stdout

    assert cli.fixtures.source_manifest(cli.root) == before


def test_stats_group_by_model_multi_model_and_unknown_fallback(cli: CliFixture) -> None:
    meta = _setup_mixed_providers(cli)

    # Multi-model Pi session must split tokens & cost across claude-sonnet-4 and gpt-5.4
    doc = _run_stats_json(cli, "--group-by", "model", "-q", "provider:pi")
    data = doc["data"]
    assert data["group_by"] == "model"
    groups = {row["key"]: row for row in data["groups"]}
    assert set(groups) == {"claude-sonnet-4", "gpt-5.4"}

    assert groups["claude-sonnet-4"]["known_messages"] == 1
    assert groups["claude-sonnet-4"]["unknown_message_count_sessions"] == 0
    assert groups["claude-sonnet-4"]["input_tokens"] == 320
    assert groups["claude-sonnet-4"]["output_tokens"] == 50
    assert groups["claude-sonnet-4"]["cache_read_tokens"] == 100
    assert groups["claude-sonnet-4"]["cache_write_tokens"] == 20
    assert groups["claude-sonnet-4"]["total_tokens"] == 370
    assert groups["claude-sonnet-4"]["recorded_cost_usd"] == pytest.approx(0.015)

    assert groups["gpt-5.4"]["known_messages"] == 1
    assert groups["gpt-5.4"]["unknown_message_count_sessions"] == 0
    assert groups["gpt-5.4"]["input_tokens"] == 300
    assert groups["gpt-5.4"]["output_tokens"] == 80
    assert groups["gpt-5.4"]["total_tokens"] == 380
    assert groups["gpt-5.4"]["recorded_cost_usd"] == pytest.approx(0.035)

    # Text output for model grouping
    text = cli.run("stats", "-d", "36500", "--group-by", "model", "-q", "provider:pi", "--lang", "en")
    assert text.returncode == 0, text.stderr
    assert "By Model" in text.stdout
    assert "claude-sonnet-4" in text.stdout
    assert "gpt-5.4" in text.stdout

    # Codex session with no model falls back to "unknown"
    codex_doc = _run_stats_json(cli, "--group-by", "model", "-q", "provider:codex path:/workspace/codex")
    codex_groups = {row["key"]: row for row in codex_doc["data"]["groups"]}
    assert "unknown" in codex_groups
    assert codex_groups["unknown"]["total_tokens"] == 650
    assert codex_groups["unknown"]["unpriced_sessions"] == 1
    assert codex_groups["unknown"]["recorded_cost_usd"] is None
    assert meta["codex_id"]


def test_stats_group_by_day_week_month_and_session(cli: CliFixture) -> None:
    meta = _setup_mixed_providers(cli)
    pi_day, pi_week, pi_month = _local_buckets(PI_TS)
    claude_day, claude_week, claude_month = _local_buckets(CLAUDE_TS)

    # Day
    day_doc = _run_stats_json(cli, "--group-by", "day", "-q", "provider:pi,claude")
    assert day_doc["data"]["group_by"] == "day"
    day_keys = {row["key"] for row in day_doc["data"]["groups"]}
    assert pi_day in day_keys
    assert claude_day in day_keys

    # Week (ISO YYYY-Www)
    week_doc = _run_stats_json(cli, "--group-by", "week", "-q", "provider:pi,claude")
    assert week_doc["data"]["group_by"] == "week"
    week_keys = {row["key"] for row in week_doc["data"]["groups"]}
    assert pi_week in week_keys
    assert claude_week in week_keys

    # Month (YYYY-MM)
    month_doc = _run_stats_json(cli, "--group-by", "month", "-q", "provider:pi,claude")
    assert month_doc["data"]["group_by"] == "month"
    month_keys = {row["key"] for row in month_doc["data"]["groups"]}
    assert pi_month in month_keys
    assert claude_month in month_keys

    # Session (key is canonical session URI)
    sess_doc = _run_stats_json(cli, "--group-by", "session", "-q", "provider:pi,opencode")
    assert sess_doc["data"]["group_by"] == "session"
    sess_by_key = {row["key"]: row for row in sess_doc["data"]["groups"]}
    pi_uri = f"pi://{meta['pi_id']}"
    assert pi_uri in sess_by_key
    assert "opencode://ses_v2" in sess_by_key
    assert sess_by_key[pi_uri]["recorded_cost_usd"] == pytest.approx(0.05)
    assert sess_by_key["opencode://ses_v2"]["recorded_cost_usd"] == pytest.approx(0.5)

    # Check Chinese headings for day/week/month/session
    for mode, expected_heading in [
        ("day", "按天"),
        ("week", "按周"),
        ("month", "按月"),
        ("session", "按会话"),
    ]:
        out = cli.run("stats", "-d", "36500", "--group-by", mode, "-q", "provider:pi", "--lang", "zh")
        assert out.returncode == 0, out.stderr
        assert expected_heading in out.stdout


def test_usage_cache_populates_invalidates_and_refreshes_on_reindex(cli: CliFixture) -> None:
    meta = _setup_mixed_providers(cli)
    cache_db = Path(cli.environment["XDG_CACHE_HOME"]) / "agent-dump" / "usage-cache.db"
    assert not cache_db.exists()

    # 1. Cold stats populates usage-cache.db
    first = _run_stats_json(cli, "-q", "provider:pi")
    assert cache_db.is_file()
    assert first["data"]["total"]["total_tokens"] == 750
    assert first["data"]["total"]["recorded_cost_usd"] == pytest.approx(0.05)

    with sqlite3.connect(cache_db) as conn:
        row = conn.execute(
            "SELECT usage_json FROM session_usage WHERE provider = 'pi' AND session_id = ?",
            (meta["pi_id"],),
        ).fetchone()
    assert row is not None
    cached_usage = json.loads(row[0])
    assert cached_usage["totals"]["total_tokens"] == 750
    assert cached_usage["totals"]["recorded_cost_usd"] == pytest.approx(0.05)
    assert sorted(cached_usage["by_model"].keys()) == ["claude-sonnet-4", "gpt-5.4"]

    # 2. Warm stats hits cache and returns identical totals
    second = _run_stats_json(cli, "-q", "provider:pi")
    assert second["data"]["total"]["total_tokens"] == 750
    assert second["data"]["total"]["recorded_cost_usd"] == pytest.approx(0.05)

    # 3. Modifying the Pi session file invalidates the fingerprint and updates totals
    extra = {
        **pi_message(
            "assistant",
            [{"type": "text", "text": "Third turn"}],
            identity="a3",
            parent="a2",
            model="gpt-5.4",
            usage={
                "input": 100,
                "output": 50,
                "cacheRead": 0,
                "cacheWrite": 0,
                "totalTokens": 150,
                "cost": {"total": 0.01},
            },
        ),
        "timestamp": PI_TS,
    }
    with meta["pi_path"].open("a", encoding="utf-8") as handle:
        handle.write(json.dumps(extra) + "\n")
    stat = meta["pi_path"].stat()
    os.utime(meta["pi_path"], (stat.st_atime, stat.st_mtime + 10))

    third = _run_stats_json(cli, "-q", "provider:pi")
    assert third["data"]["total"]["total_tokens"] == 900
    assert third["data"]["total"]["recorded_cost_usd"] == pytest.approx(0.06)

    # 4. `reindex` clears and refreshes usage-cache.db
    with sqlite3.connect(cache_db) as conn:
        conn.execute(
            "UPDATE session_usage SET usage_json = '{\"totals\":{\"total_tokens\":999999}}' WHERE provider = 'pi'"
        )
        conn.commit()
    reindex = cli.run("reindex", "-d", "36500", "-q", "provider:pi", "--lang", "en")
    assert reindex.returncode == 0, reindex.stderr

    with sqlite3.connect(cache_db) as conn:
        refreshed = conn.execute(
            "SELECT usage_json FROM session_usage WHERE provider = 'pi' AND session_id = ?",
            (meta["pi_id"],),
        ).fetchone()
    assert refreshed is not None
    refreshed_usage = json.loads(refreshed[0])
    assert refreshed_usage["totals"]["total_tokens"] == 900
    assert refreshed_usage["totals"]["recorded_cost_usd"] == pytest.approx(0.06)


def test_stats_filters_and_group_by_mode_validation(cli: CliFixture) -> None:
    _setup_mixed_providers(cli)

    # Date range filter (--since / --until) isolates February Claude session from January Pi session
    feb = _run_stats_json(cli, "--since", "2026-02-01", "--until", "2026-02-28", "-q", "provider:pi,claude")
    feb_providers = {row["key"] for row in feb["data"]["groups"]}
    assert "claudecode" in feb_providers
    assert "pi" not in feb_providers

    # --group-by with non-stats mode must fail cleanly
    for bad_args in [
        ("list", "--group-by", "model"),
        ("search", "hello", "--group-by", "day"),
    ]:
        res = cli.run(*bad_args, "--lang", "en")
        assert res.returncode == 1
        assert "--group-by" in res.stderr


def test_stats_handles_corrupt_session_gracefully(cli: CliFixture) -> None:
    _setup_mixed_providers(cli)

    # Create a Codex session file that passes discovery (valid header) but cannot be read by replacing
    # its content with invalid UTF-8 / corrupt bytes after a valid first line? Actually Codex skips bad
    # JSONL lines; instead create a directory or unreadable file, OR corrupt OpenCode SQLite table!
    # An unreadable file (chmod 000) won't be discovered if discovery opens it; for OpenCode v2,
    # a session_v2 row whose session_message row has corrupt JSON or missing table triggers Provider::read error.
    # Let's add a second session in OpenCode v2 with a malformed JSON payload in session_message if read fails,
    # OR test unreadable session file where discovery succeeds (Pi discovers by filename/header? No, Pi reads header).
    # Simplest deterministic read failure: corrupt the session_message table in a separate OpenCode DB?
    # Wait: OpenCode discovery queries session_v2, and Provider::read queries session_message!
    opencode_db = cli.root / "sources" / "opencode" / "opencode.db"
    with sqlite3.connect(opencode_db) as conn:
        conn.execute("DROP TABLE session_message")
        conn.commit()

    completed = cli.run("stats", "--json", "-d", "36500", "-q", "provider:opencode,pi", "--lang", "en")
    assert completed.returncode == 0, completed.stdout + completed.stderr
    doc = json.loads(completed.stdout)
    assert doc["status"] == "partial"
    assert any(item["provider"] == "opencode" and item["id"] == "ses_v2" for item in doc["failed_sessions"])
    # Pi session is still aggregated despite OpenCode read failure
    groups = {row["key"]: row for row in doc["data"]["groups"]}
    assert "pi" in groups
    assert groups["pi"]["total_tokens"] == 750


def test_claude_cache_creation_tiers_and_advisor_iterations(cli: CliFixture) -> None:
    session_id = "019c213e-c251-73a3-af66-000000000404"
    create_claude(
        cli,
        [
            claude_event(
                "user", "Check tiers and advisor", identity="u1", timestamp=CLAUDE_TS, cwd="/workspace/claude"
            ),
            {
                **claude_event(
                    "assistant",
                    [{"type": "text", "text": "Step 1"}],
                    identity="a1",
                    timestamp=CLAUDE_TS,
                    cwd="/workspace/claude",
                ),
                "requestId": "req-tier",
                "message": {
                    "role": "assistant",
                    "model": "claude-sonnet-4-6",
                    "content": [{"type": "text", "text": "Step 1"}],
                    "usage": {
                        "input_tokens": 100,
                        "output_tokens": 40,
                        "cache_read_input_tokens": 200,
                        "cache_creation": {
                            "ephemeral_5m_input_tokens": 30,
                            "ephemeral_1h_input_tokens": 20,
                        },
                        "iterations": [
                            {
                                "type": "message",
                                "input_tokens": 100,
                                "output_tokens": 40,
                                "cache_read_input_tokens": 200,
                                "cache_creation_input_tokens": 50,
                            },
                            {
                                "type": "advisor_message",
                                "model": "claude-opus-4-6",
                                "input_tokens": 500,
                                "output_tokens": 80,
                                "cache_read_input_tokens": 1000,
                                "cache_creation": {
                                    "ephemeral_5m_input_tokens": 40,
                                    "ephemeral_1h_input_tokens": 20,
                                },
                            },
                        ],
                    },
                },
            },
            {
                **claude_event(
                    "assistant",
                    [{"type": "text", "text": "Step 2"}],
                    identity="a2",
                    timestamp=CLAUDE_TS,
                    cwd="/workspace/claude",
                ),
                "requestId": "req-explicit-write",
                "message": {
                    "role": "assistant",
                    "model": "claude-sonnet-4-6",
                    "content": [{"type": "text", "text": "Step 2"}],
                    "usage": {
                        "input_tokens": 60,
                        "output_tokens": 15,
                        "cache_creation_input_tokens": 40,
                        "cache_creation": {
                            "ephemeral_5m_input_tokens": 30,
                            "ephemeral_1h_input_tokens": 10,
                        },
                    },
                },
            },
        ],
        identity=session_id,
    )

    exported = cli.run(f"claude://{session_id}", "--format", "json", "--output", "exports")
    assert exported.returncode == 0, exported.stderr
    payload = json.loads((cli.root / "exports/claudecode" / f"{session_id}.json").read_text(encoding="utf-8"))
    # Sonnet: (100+200+50) + (60+40) = 450 in, 55 out, 200 cache_read, 90 cache_write
    # Opus:   (500+1000+60) = 1560 in, 80 out, 1000 cache_read, 60 cache_write
    assert payload["stats"]["total_input_tokens"] == 2010
    assert payload["stats"]["total_output_tokens"] == 135

    doc = _run_stats_json(cli, "--group-by", "model", "-q", "provider:claude")
    groups = {row["key"]: row for row in doc["data"]["groups"]}
    assert set(groups) == {"claude-sonnet-4-6", "claude-opus-4-6"}
    assert groups["claude-sonnet-4-6"]["input_tokens"] == 450
    assert groups["claude-sonnet-4-6"]["output_tokens"] == 55
    assert groups["claude-sonnet-4-6"]["cache_read_tokens"] == 200
    assert groups["claude-sonnet-4-6"]["cache_write_tokens"] == 90
    assert groups["claude-sonnet-4-6"]["total_tokens"] == 505

    assert groups["claude-opus-4-6"]["input_tokens"] == 1560
    assert groups["claude-opus-4-6"]["output_tokens"] == 80
    assert groups["claude-opus-4-6"]["cache_read_tokens"] == 1000
    assert groups["claude-opus-4-6"]["cache_write_tokens"] == 60
    assert groups["claude-opus-4-6"]["total_tokens"] == 1640
