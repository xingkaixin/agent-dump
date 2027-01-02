"""Dim multi-channel SQLite discovery, transcript projection, stats, and HTML tool visualization contracts."""

import json
from pathlib import Path
import sqlite3

from cli_fixture import IDENTITY
import pytest

CHILD_ID = "019c213e-c251-73a3-af66-000000000002"
NIGHTLY_ID = "019c213e-c251-73a3-af66-000000000003"


def create_dim_db(path: Path) -> sqlite3.Connection:
    path.parent.mkdir(parents=True, exist_ok=True)
    conn = sqlite3.connect(path)
    conn.execute("PRAGMA journal_mode = WAL")
    conn.executescript(
        """
        CREATE TABLE providers (
            provider_id TEXT NOT NULL PRIMARY KEY,
            version INTEGER NOT NULL,
            record TEXT NOT NULL
        );
        CREATE TABLE agent_sessions (
            session_id TEXT NOT NULL PRIMARY KEY,
            config TEXT NOT NULL,
            created_at_ms INTEGER NOT NULL,
            leader_session_id TEXT,
            origin TEXT NOT NULL DEFAULT 'client'
        );
        CREATE TABLE session_metadata (
            session_id TEXT NOT NULL PRIMARY KEY,
            revision INTEGER NOT NULL,
            title TEXT,
            title_source TEXT
        );
        CREATE TABLE session_catalog (
            session_id TEXT NOT NULL PRIMARY KEY,
            updated_at_ms INTEGER NOT NULL,
            preview TEXT,
            cwd TEXT NOT NULL
        );
        CREATE TABLE timeline_branches (
            session_id TEXT NOT NULL,
            branch_id TEXT NOT NULL,
            info TEXT NOT NULL,
            sequence INTEGER NOT NULL,
            PRIMARY KEY (session_id, branch_id)
        );
        CREATE TABLE timeline_events (
            session_id TEXT NOT NULL,
            branch_id TEXT NOT NULL,
            sequence INTEGER NOT NULL,
            last_sequence INTEGER NOT NULL,
            batch_end INTEGER NOT NULL,
            kind TEXT NOT NULL,
            body TEXT NOT NULL,
            has_user INTEGER NOT NULL DEFAULT 0,
            PRIMARY KEY (session_id, branch_id, sequence)
        );
        """
    )
    return conn


def event_body(event_id: str, seq: int, create_at: int, ev_type: str, name: str, data: dict) -> str:
    return json.dumps(
        {
            "encoding": "event",
            "record": {
                "event": {
                    "id": event_id,
                    "sequence": seq,
                    "create_at": create_at,
                    "type": ev_type,
                    "name": name,
                    "data": data,
                },
                "refs": None,
                "trace": None,
                "batch_end": seq,
            },
        },
        ensure_ascii=False,
    )


def output_body(
    turn_id: str, request_id: str, started_at: int, ev_type: str, name: str, deltas: list[tuple[int, int, str]]
) -> str:
    records = [
        {
            "event": {
                "id": f"ev-{seq}",
                "sequence": seq,
                "create_at": ts,
                "type": ev_type,
                "name": name,
                "data": {"turn_id": turn_id, "request_id": request_id, "delta": delta},
            },
            "refs": None,
            "trace": None,
            "batch_end": seq,
        }
        for seq, ts, delta in deltas
    ]
    return json.dumps(
        {
            "encoding": "output",
            "turn_id": turn_id,
            "request_id": request_id,
            "started_at": started_at,
            "records": records,
        },
        ensure_ascii=False,
    )


def insert_event(
    conn: sqlite3.Connection,
    session_id: str,
    seq: int,
    kind: str,
    body: str,
    *,
    last_seq: int | None = None,
    has_user: int = 0,
) -> None:
    end = last_seq if last_seq is not None else seq
    conn.execute(
        "INSERT INTO timeline_events VALUES (?, 'main', ?, ?, ?, ?, ?, ?)",
        (session_id, seq, end, end, kind, body, has_user),
    )


def seed_alpha_db(db_path: Path) -> None:
    with create_dim_db(db_path) as conn:
        conn.execute(
            "INSERT INTO providers VALUES (?, 1, ?)",
            (
                "prov-ark",
                json.dumps({"displayName": "Volcengine Ark", "credential": "super-secret-token"}),
            ),
        )
        conn.execute(
            "INSERT INTO agent_sessions VALUES (?, ?, ?, NULL, 'acp')",
            (
                IDENTITY,
                json.dumps({"cwd": "/work/dim-app", "model": {"providerId": "prov-ark", "modelId": "gpt-5"}}),
                1_768_478_400_000,
            ),
        )
        conn.execute(
            "INSERT INTO session_metadata VALUES (?, 1, ?, 'auto')",
            (IDENTITY, "<user_request> Review PRs </user_request> <t3_code_instructions> ## T3"),
        )
        conn.execute(
            "INSERT INTO session_catalog VALUES (?, ?, 'Review PRs', '/work/dim-app')",
            (IDENTITY, 1_768_478_460_000),
        )
        conn.execute("INSERT INTO timeline_branches VALUES (?, 'main', '{\"id\":\"main\"}', 20)", (IDENTITY,))

        insert_event(
            conn,
            IDENTITY,
            1,
            "input/message",
            event_body(
                "sys-1",
                1,
                1_768_478_400_100,
                "input",
                "message",
                {"blocks": [{"type": "raw", "text": '<dim-state source="env">ignore</dim-state>'}]},
            ),
        )
        insert_event(
            conn,
            IDENTITY,
            2,
            "input/message",
            event_body(
                "u-1",
                2,
                1_768_478_401_000,
                "input",
                "message",
                {
                    "user": {
                        "content": [
                            {
                                "type": "text",
                                "text": "<user_request>\nReview dim-needle-alpha PRs\n</user_request>\n<t3_code_instructions>skip</t3_code_instructions>",
                            },
                            {"type": "text", "text": '<dim-hooks kind="submit">hook</dim-hooks>'},
                        ]
                    }
                },
            ),
            has_user=1,
        )
        insert_event(
            conn,
            IDENTITY,
            3,
            "model/call",
            event_body(
                "mc-1",
                3,
                1_768_478_402_000,
                "model",
                "call",
                {"request_id": "req-1", "request": {"providerId": "prov-ark", "modelId": "gpt-5"}},
            ),
        )
        insert_event(
            conn,
            IDENTITY,
            4,
            "step/thinking",
            output_body(
                "t-1", "req-1", 1_768_478_403_000, "step", "thinking", [(4, 1_768_478_403_000, "Inspecting git log")]
            ),
        )
        insert_event(
            conn,
            IDENTITY,
            5,
            "step/tool-use",
            event_body(
                "tu-1",
                5,
                1_768_478_404_000,
                "step",
                "tool-use",
                {
                    "request_id": "req-1",
                    "call": {
                        "id": "call-exec",
                        "name": "exec",
                        "input": {"command": "git status", "title": "Check repo"},
                    },
                },
            ),
        )
        insert_event(
            conn,
            IDENTITY,
            6,
            "step/tool-call",
            event_body(
                "tc-1",
                6,
                1_768_478_404_500,
                "step",
                "tool-call",
                {
                    "request_id": "req-1",
                    "calls": [
                        {"id": "call-exec", "name": "exec", "input": {"command": "git status", "title": "Check repo"}},
                        {"id": "call-edit", "name": "edit", "input": {"path": "/work/dim-app/src/main.rs"}},
                        {
                            "id": "call-ask",
                            "name": "ask_user",
                            "input": {
                                "questions": [
                                    {
                                        "id": "q1",
                                        "header": "Ship",
                                        "question": "Merge now?",
                                        "options": [{"label": "Yes (Recommended)"}, {"label": "Later"}],
                                    }
                                ]
                            },
                        },
                        {
                            "id": "call-todo",
                            "name": "todo_write",
                            "input": {
                                "todos": [
                                    {"content": "Parse Dim", "status": "completed"},
                                    {"content": "Render HTML", "status": "in_progress"},
                                ]
                            },
                        },
                        {
                            "id": "call-agent",
                            "name": "agent",
                            "input": {"action": "spawn", "title": "Audit", "profile": {"name": "Reviewer"}},
                        },
                    ],
                },
            ),
        )
        insert_event(
            conn,
            IDENTITY,
            7,
            "step/text",
            output_body(
                "t-1", "req-1", 1_768_478_405_000, "step", "text", [(7, 1_768_478_405_000, "All checks look solid.")]
            ),
        )
        insert_event(
            conn,
            IDENTITY,
            8,
            "step/model-content",
            event_body(
                "mcont-1",
                8,
                1_768_478_405_500,
                "step",
                "model-content",
                {
                    "request_id": "req-1",
                    "content": [
                        {"type": "text", "text": "All checks look solid."},
                        {"type": "tool_use", "id": "call-exec", "name": "exec", "input": {"command": "git status"}},
                    ],
                },
            ),
        )
        insert_event(
            conn,
            IDENTITY,
            9,
            "model/usage",
            event_body(
                "usg-1",
                9,
                1_768_478_406_000,
                "model",
                "usage",
                {
                    "request_id": "req-1",
                    "usage": {
                        "promptTokens": 1000.0,
                        "completionTokens": 200.0,
                        "totalTokens": 1200.0,
                        "cacheReadTokens": 300.0,
                        "reasoningTokens": 50.0,
                        "cost": 0.025,
                        "currency": "USD",
                    },
                },
            ),
        )
        insert_event(
            conn,
            IDENTITY,
            10,
            "step/model-output-end",
            event_body(
                "end-1",
                10,
                1_768_478_406_500,
                "step",
                "model-output-end",
                {"request_id": "req-1", "status": "completed", "finish_reason": "end_turn"},
            ),
        )
        insert_event(
            conn,
            IDENTITY,
            11,
            "step/tool-result",
            event_body(
                "tr-1",
                11,
                1_768_478_409_000,
                "step",
                "tool-result",
                {
                    "request_id": "req-1",
                    "results": [
                        {
                            "call_id": "call-exec",
                            "result": {
                                "content": "On branch main\n",
                                "structuredContent": {"exitCode": 0, "wallTimeMs": 42, "cwd": "/work/dim-app"},
                            },
                        },
                        {
                            "call_id": "call-edit",
                            "result": {
                                "content": "Edited src/main.rs",
                                "structuredContent": {
                                    "fileChange": {"hunks": "@@ -1,1 +1,1 @@\n-fn old() {}\n+fn new() {}"}
                                },
                            },
                        },
                        {
                            "call_id": "call-ask",
                            "result": {
                                "content": "Answered",
                                "structuredContent": {"answers": [{"questionId": "q1", "selected": ["Yes"]}]},
                            },
                        },
                        {
                            "call_id": "call-todo",
                            "result": {"content": "Updated todos"},
                        },
                        {
                            "call_id": "call-agent",
                            "result": {
                                "content": "Spawned child",
                                "structuredContent": {"sessionId": CHILD_ID, "status": "completed"},
                            },
                        },
                    ],
                },
            ),
        )
        conn.commit()


def seed_beta_child_db(db_path: Path) -> None:
    with create_dim_db(db_path) as conn:
        conn.execute(
            "INSERT INTO agent_sessions VALUES (?, ?, ?, ?, 'internal')",
            (
                CHILD_ID,
                json.dumps({"cwd": "/work/dim-app", "model": {"providerId": "openai", "modelId": "gpt-5-mini"}}),
                1_768_478_410_000,
                IDENTITY,
            ),
        )
        conn.execute(
            "INSERT INTO session_catalog VALUES (?, ?, 'Audit', '/work/dim-app')",
            (CHILD_ID, 1_768_478_430_000),
        )
        conn.execute("INSERT INTO timeline_branches VALUES (?, 'main', '{\"id\":\"main\"}', 2)", (CHILD_ID,))
        insert_event(
            conn,
            CHILD_ID,
            1,
            "input/message",
            event_body(
                "cu-1",
                1,
                1_768_478_411_000,
                "input",
                "message",
                {"user": {"content": [{"type": "text", "text": "Audit dim-needle-beta"}]}},
            ),
            has_user=1,
        )
        insert_event(
            conn,
            CHILD_ID,
            2,
            "step/model-content",
            event_body(
                "cmc-1",
                2,
                1_768_478_415_000,
                "step",
                "model-content",
                {"request_id": "creq-1", "content": [{"type": "text", "text": "Audit passed."}]},
            ),
        )
        conn.commit()


def run_json(cli, *args: str):
    result = cli.run(*args, "--json", "--lang", "en")
    assert result.returncode == 0, result.stdout + result.stderr
    document = json.loads(result.stdout)
    assert document["status"] == "ok", document
    return document["data"]


def test_dim_multi_channel_discovery_exports_html_and_stats(cli):
    home = Path(cli.environment["HOME"])
    cli.environment.pop("DIMCODE_HOME", None)

    seed_beta_child_db(home / ".dimcode" / "rust" / "dimcode.sqlite")
    seed_alpha_db(home / ".dimcode-alpha" / "rust" / "dimcode.sqlite")

    listed = run_json(cli, "--list", "-d", "36500", "-q", "provider:dim")
    assert {item["id"] for item in listed} == {IDENTITY, CHILD_ID}

    alpha_list = next(item for item in listed if item["id"] == IDENTITY)
    assert alpha_list["uri"] == f"dim://{IDENTITY}"
    assert alpha_list["title"] == "Review dim-needle-alpha PRs"
    assert alpha_list["working_directory"] == "/work/dim-app"
    assert alpha_list["model"] == "gpt-5"
    assert alpha_list["message_count"] == 2

    alpha_head = run_json(cli, f"dim://{IDENTITY}", "--head")
    assert alpha_head["subtargets"] == [CHILD_ID]

    # Export JSON, Markdown, and offline HTML with rich Dim tool visualization.
    exported = cli.run(f"dim://{IDENTITY}", "--format", "json,md,html", "--output", "exports")
    assert exported.returncode == 0, exported.stdout + exported.stderr
    child_exported = cli.run(f"dim://{CHILD_ID}", "--format", "json", "--output", "exports")
    assert child_exported.returncode == 0, child_exported.stdout + child_exported.stderr

    payload = json.loads((cli.root / f"exports/dim/{IDENTITY}.json").read_text(encoding="utf-8"))
    assert "super-secret-token" not in json.dumps(payload)
    assert payload["stats"]["total_input_tokens"] == 1000
    assert payload["stats"]["total_output_tokens"] == 200
    assert payload["stats"]["total_tokens"] == 1200
    assert payload["messages"][1]["provider"] == "Volcengine Ark"
    assert payload["messages"][1]["subagent_id"] == CHILD_ID

    child_payload = json.loads((cli.root / f"exports/dim/{CHILD_ID}.json").read_text(encoding="utf-8"))
    assert child_payload["parent_session_id"] == IDENTITY

    html = (cli.root / f"exports/dim/{IDENTITY}.html").read_text(encoding="utf-8")
    assert "Check repo" in html
    assert "exit 0" in html
    assert "42 ms" in html
    assert "diff-add" in html and "diff-del" in html
    assert "ask-card" in html and "ask-opt-chosen" in html
    assert "todo-list" in html and "1 completed · 1 in_progress" in html
    assert "agent · spawn" in html
    assert "http://" not in html and "https://" not in html

    # Full-text search and facets.
    hits = run_json(
        cli, "--search", "dim-needle-alpha", "-d", "36500", "-q", "provider:dim file:src/main.rs has:subagent"
    )
    assert [hit["id"] for hit in hits] == [IDENTITY]

    # Token & recorded USD cost stats (no reasoning double counting).
    stats = run_json(cli, "--stats", "-d", "36500", "-q", "provider:dim")
    assert stats["total"]["sessions"] == 2
    assert stats["total"]["input_tokens"] == 1000
    assert stats["total"]["output_tokens"] == 200
    assert stats["total"]["cache_read_tokens"] == 300
    assert stats["total"]["total_tokens"] == 1200
    assert stats["total"]["recorded_cost_usd"] == pytest.approx(0.025)

    # Raw export is rejected cleanly for SQLite-backed Dim sessions.
    raw = cli.run(f"dim://{IDENTITY}", "--format", "raw", "--output", "exports")
    assert raw.returncode == 1


def test_dimcode_home_isolation_and_corrupt_channel_partial_status(cli):
    home = Path(cli.environment["HOME"])
    cli.environment.pop("DIMCODE_HOME", None)

    alpha_home = home / ".dimcode-alpha"
    seed_alpha_db(alpha_home / "rust" / "dimcode.sqlite")
    seed_beta_child_db(home / ".dimcode" / "rust" / "dimcode.sqlite")

    # Corrupt nightly DB alongside valid alpha & beta DBs -> partial status with good sessions preserved.
    bad_nightly = home / ".dimcode-nightly" / "rust" / "dimcode.sqlite"
    bad_nightly.parent.mkdir(parents=True, exist_ok=True)
    bad_nightly.write_bytes(b"corrupt sqlite header")

    partial = cli.run("--list", "--json", "-d", "36500", "-q", "provider:dim", "--lang", "en")
    assert partial.returncode == 0, partial.stdout + partial.stderr
    doc = json.loads(partial.stdout)
    assert doc["status"] == "partial"
    assert doc["failed_providers"] == ["dim"]
    assert {item["id"] for item in doc["data"]} == {IDENTITY, CHILD_ID}

    # Explicit DIMCODE_HOME isolates strictly to that home and ignores sibling channels.
    cli.environment["DIMCODE_HOME"] = str(alpha_home)
    isolated = run_json(cli, "--list", "-d", "36500", "-q", "provider:dim")
    assert [item["id"] for item in isolated] == [IDENTITY]
