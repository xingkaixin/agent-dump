"""Pi Roam sessions, subagents, WAL reading, and export contracts."""

import json
from pathlib import Path
import sqlite3

from cli_fixture import IDENTITY
import pytest

ROOT_WS = "01a29b91-ffa2-719b-938b-29d0dfe92149"
PROJECT_WS = "01a29b99-4815-719b-938b-2df078288e58"
EMPTY_ID = "01a29b95-1121-719b-938b-2b73a2c8dd22"
SECOND_ID = "01a29b98-e30f-719b-938b-2d2ec8ee295b"


def create_server_db(path: Path) -> sqlite3.Connection:
    path.parent.mkdir(parents=True, exist_ok=True)
    conn = sqlite3.connect(path)
    conn.execute("PRAGMA journal_mode = WAL")
    conn.executescript(
        """
        CREATE TABLE "pi.sessions.store:pi.sessions.agents" (
            "agentThing" TEXT NOT NULL PRIMARY KEY,
            "session" TEXT NOT NULL,
            "createdAt" INTEGER NOT NULL,
            "model" TEXT NOT NULL,
            "location" TEXT NOT NULL,
            "lastMessageAt" INTEGER NOT NULL,
            "answeredAt" INTEGER NOT NULL,
            "standIn" TEXT NOT NULL DEFAULT '',
            "main" TEXT NOT NULL DEFAULT '1'
        );
        CREATE TABLE "pi.sessions.store:pi.sessions.conversations" (
            "agentThing" TEXT NOT NULL,
            "conversation" TEXT NOT NULL,
            "name" TEXT NOT NULL,
            "model" TEXT NOT NULL,
            "location" TEXT NOT NULL,
            "lastActivityAt" INTEGER NOT NULL,
            "archived" INTEGER NOT NULL DEFAULT 0,
            "subagent" INTEGER NOT NULL DEFAULT 0,
            "forked" INTEGER NOT NULL DEFAULT 0,
            PRIMARY KEY ("agentThing", "conversation")
        );
        CREATE TABLE "pi.sessions.store:pi.sessions.settings" (
            "agentThing" TEXT NOT NULL,
            "conversation" TEXT NOT NULL,
            "name" TEXT NOT NULL DEFAULT '',
            "forkedAt" INTEGER,
            PRIMARY KEY ("agentThing", "conversation")
        );
        CREATE TABLE "pi.things.store:pi.things.workspaces" (
            "workspace" TEXT NOT NULL PRIMARY KEY,
            "kind" TEXT NOT NULL,
            "name" TEXT NOT NULL,
            "parent" TEXT NOT NULL,
            "madeAt" INTEGER NOT NULL,
            "touchedAt" INTEGER NOT NULL,
            "archived" INTEGER NOT NULL DEFAULT 0
        );
        """
    )
    return conn


def create_worker_db(path: Path) -> sqlite3.Connection:
    path.parent.mkdir(parents=True, exist_ok=True)
    conn = sqlite3.connect(path)
    conn.execute("PRAGMA journal_mode = WAL")
    conn.executescript(
        """
        CREATE TABLE "pi.harness.durable:conversations" (
            "id" INTEGER NOT NULL PRIMARY KEY,
            "owner_conversation_id" INTEGER NOT NULL,
            "owner_task_id" INTEGER NOT NULL,
            "record" TEXT NOT NULL
        );
        CREATE TABLE "pi.harness.durable:entries" (
            "id" INTEGER NOT NULL PRIMARY KEY,
            "conversation_id" INTEGER NOT NULL,
            "commit_seq" INTEGER NOT NULL,
            "record" TEXT NOT NULL
        );
        """
    )
    return conn


def insert_entry(conn: sqlite3.Connection, entry_id: int, conv_id: int, record: dict) -> None:
    conn.execute(
        'INSERT INTO "pi.harness.durable:entries" VALUES (?, ?, ?, ?)',
        (entry_id, conv_id, entry_id, json.dumps(record, ensure_ascii=False)),
    )


def seed_instance(instance: Path) -> None:
    with create_server_db(instance / "server/store.sqlite") as server:
        server.execute(
            'INSERT INTO "pi.things.store:pi.things.workspaces" VALUES (?, ?, ?, ?, ?, ?, 0)',
            (ROOT_WS, "pi.things.pi", "Root", "", 1_768_478_000_000, 1_768_478_000_000),
        )
        server.execute(
            'INSERT INTO "pi.things.store:pi.things.workspaces" VALUES (?, ?, ?, ?, ?, ?, 0)',
            (PROJECT_WS, "pi.coding.project", "bot", ROOT_WS, 1_768_478_100_000, 1_768_478_100_000),
        )
        server.execute(
            'INSERT INTO "pi.things.store:pi.things.workspaces" VALUES (?, ?, ?, ?, ?, ?, 0)',
            (IDENTITY, "pi.sessions.session", "Roam Feature", PROJECT_WS, 1_768_478_400_000, 1_768_478_500_000),
        )
        server.execute(
            'INSERT INTO "pi.things.store:pi.things.workspaces" VALUES (?, ?, ?, ?, ?, ?, 0)',
            (EMPTY_ID, "pi.sessions.session", "My first session", ROOT_WS, 1_768_478_200_000, 1_768_478_200_000),
        )
        server.execute(
            'INSERT INTO "pi.sessions.store:pi.sessions.agents" VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?)',
            (
                "agent-1",
                IDENTITY,
                1_768_478_400_000,
                json.dumps({"provider": "p1", "model": "gpt-6.3-astra", "thinking": "medium"}),
                json.dumps({"machine": "m1", "folder": "/workspace/bot"}),
                1_768_478_500_000,
                1_768_478_500_000,
                "",
                "1",
            ),
        )
        server.execute(
            'INSERT INTO "pi.sessions.store:pi.sessions.agents" VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?)',
            ("agent-empty", EMPTY_ID, 1_768_478_200_000, "null", "null", 0, 0, "My first session", "1"),
        )
        server.execute(
            'INSERT INTO "pi.sessions.store:pi.sessions.conversations" VALUES (?, ?, ?, ?, ?, ?, 0, 0, 0)',
            ("agent-1", "1", "main", "null", "null", 1_768_478_500_000),
        )
        server.execute(
            'INSERT INTO "pi.sessions.store:pi.sessions.conversations" VALUES (?, ?, ?, ?, ?, ?, 0, 1, 1)',
            (
                "agent-1",
                "2",
                "Reviewer",
                json.dumps({"provider": "p1", "model": "claude-sonnet-4", "thinking": "low"}),
                json.dumps({"machine": "m1", "folder": "/workspace/bot"}),
                1_768_478_460_000,
            ),
        )
        server.execute(
            'INSERT INTO "pi.sessions.store:pi.sessions.settings" VALUES (?, ?, ?, ?)',
            ("agent-1", "2", "Reviewer", 12),
        )
        server.commit()

    with create_worker_db(instance / "workers" / EMPTY_ID / "store.sqlite") as empty_worker:
        empty_worker.execute(
            'INSERT INTO "pi.harness.durable:conversations" VALUES (1, 0, 0, ?)',
            (json.dumps({"id": 1}),),
        )
        empty_worker.commit()

    with create_worker_db(instance / "workers" / IDENTITY / "store.sqlite") as worker:
        worker.execute(
            'INSERT INTO "pi.harness.durable:conversations" VALUES (1, 0, 0, ?)',
            (json.dumps({"id": 1}),),
        )
        worker.execute(
            'INSERT INTO "pi.harness.durable:conversations" VALUES (2, 1, 50, ?)',
            (
                json.dumps(
                    {"id": 2, "parent": {"conversationId": 1, "at": 12}, "owner": {"conversationId": 1, "taskId": 50}}
                ),
            ),
        )
        insert_entry(
            worker,
            8,
            1,
            {
                "id": 8,
                "conversationId": 1,
                "kind": "pi.harness.input",
                "data": {"author": {"kind": "person", "person": "p1", "name": "Kevin"}},
                "model": [
                    {
                        "role": "user",
                        "content": [
                            {"type": "text", "text": '<sender kind="person" name="Kevin"/>'},
                            {"type": "text", "text": "Implement pi-roam needle-main"},
                        ],
                        "timestamp": 1_768_478_401_000,
                    }
                ],
            },
        )
        insert_entry(
            worker,
            12,
            1,
            {
                "id": 12,
                "conversationId": 1,
                "kind": "pi.assistant",
                "model": [
                    {
                        "role": "assistant",
                        "provider": "openai",
                        "model": "gpt-6.3-astra",
                        "stopReason": "toolUse",
                        "timestamp": 1_768_478_410_000,
                        "usage": {
                            "input": 1000,
                            "output": 200,
                            "cacheRead": 500,
                            "cacheWrite": 0,
                            "reasoning": 50,
                            "totalTokens": 1700,
                            "cost": {"total": 0.05},
                        },
                        "content": [
                            {"type": "thinking", "thinking": "Delegate review"},
                            {"type": "toolCall", "id": "cm-1", "name": "codemode", "arguments": {"code": "spawn()"}},
                        ],
                    }
                ],
            },
        )
        insert_entry(
            worker,
            15,
            1,
            {
                "id": 15,
                "conversationId": 1,
                "kind": "pi.tool-result",
                "data": {"diagnostics": []},
                "model": [
                    {
                        "role": "toolResult",
                        "toolCallId": "cm-1",
                        "toolName": "codemode",
                        "isError": False,
                        "timestamp": 1_768_478_415_000,
                        "content": [{"type": "text", "text": "Script completed"}],
                        "details": {
                            "calls": [
                                {
                                    "id": 1,
                                    "name": "pi__subagents__tools__spawn",
                                    "args": '{"name":"Reviewer","task":"Check edge cases"}',
                                    "status": "ok",
                                    "durationMs": 25,
                                    "subject": {"conversation": "2"},
                                }
                            ]
                        },
                    }
                ],
            },
        )
        insert_entry(
            worker,
            20,
            2,
            {
                "id": 20,
                "conversationId": 2,
                "kind": "pi.harness.input",
                "data": {"author": {"kind": "conversation", "conversation": "1", "name": "main", "main": True}},
                "model": [
                    {
                        "role": "user",
                        "content": [
                            {"type": "text", "text": '<sender kind="conversation" name="main"/>'},
                            {"type": "text", "text": "Check edge cases needle-subagent"},
                        ],
                        "timestamp": 1_768_478_420_000,
                    }
                ],
            },
        )
        insert_entry(
            worker,
            21,
            2,
            {
                "id": 21,
                "conversationId": 2,
                "kind": "pi.assistant",
                "model": [
                    {
                        "role": "assistant",
                        "provider": "anthropic",
                        "model": "claude-sonnet-4",
                        "stopReason": "stop",
                        "timestamp": 1_768_478_460_000,
                        "usage": {
                            "input": 300,
                            "output": 100,
                            "cacheRead": 0,
                            "cacheWrite": 0,
                            "reasoning": 0,
                            "totalTokens": 400,
                            "cost": {"total": 0.01},
                        },
                        "content": [{"type": "text", "text": "Edge cases look clean."}],
                    }
                ],
            },
        )
        worker.commit()


def run_json(cli, *args: str):
    result = cli.run(*args, "--json")
    assert result.returncode == 0, result.stdout + result.stderr
    return json.loads(result.stdout)["data"]


def test_pi_roam_list_export_search_stats_and_subagents(cli):
    root = cli.root / "sources/pi-roam"
    seed_instance(root / "default")
    child_id = f"{IDENTITY}.2"

    items = {item["id"]: item for item in run_json(cli, "--list", "-d", "36500", "-q", "provider:pi-roam")}
    assert set(items) == {IDENTITY, child_id}
    assert items[IDENTITY]["uri"] == f"pi-roam://{IDENTITY}"
    assert items[IDENTITY]["title"] == "Roam Feature"
    assert items[IDENTITY]["working_directory"] == "/workspace/bot"
    assert items[child_id]["uri"] == f"pi-roam://{child_id}"
    assert items[child_id]["title"] == "Reviewer"

    head = run_json(cli, f"pi-roam://{IDENTITY}", "--head")
    assert head["subtargets"] == [child_id]

    # has:subagent filter finds the parent session.
    sub_filtered = {
        item["id"] for item in run_json(cli, "--list", "-d", "36500", "-q", "provider:pi-roam has:subagent")
    }
    assert sub_filtered == {IDENTITY}

    # Export main and child sessions as JSON + Markdown; verify readable child filenames and parent_session_id.
    exported_main = cli.run(f"pi-roam://{IDENTITY}", "--format", "json,md", "--output", "exports")
    assert exported_main.returncode == 0, exported_main.stderr
    exported_child = cli.run(f"pi-roam://{child_id}", "--format", "json,md", "--output", "exports")
    assert exported_child.returncode == 0, exported_child.stderr

    main_payload = json.loads((cli.root / f"exports/pi-roam/{IDENTITY}.json").read_text())
    child_payload = json.loads((cli.root / f"exports/pi-roam/{child_id}.json").read_text())
    assert main_payload["stats"]["total_tokens"] == 1700
    assert main_payload["messages"][1]["subagent_id"] == child_id
    assert main_payload["messages"][1]["parts"][2]["subagent_id"] == child_id
    assert main_payload["messages"][1]["parts"][2]["nickname"] == "Reviewer"
    assert child_payload["parent_session_id"] == IDENTITY
    assert child_payload["stats"]["total_tokens"] == 400
    assert len(child_payload["messages"]) == 2

    # Full-text search matches both main and subagent transcripts.
    main_hits = run_json(cli, "--search", "needle-main", "-d", "36500", "-q", "provider:pi-roam")
    assert [hit["id"] for hit in main_hits] == [IDENTITY]
    sub_hits = run_json(cli, "--search", "needle-subagent", "-d", "36500", "-q", "provider:pi-roam")
    assert [hit["id"] for hit in sub_hits] == [child_id]

    # Usage stats do not double-count parent tokens inside the forked subagent.
    stats = run_json(cli, "--stats", "-d", "36500", "-q", "provider:pi-roam")
    assert stats["total"]["sessions"] == 2
    assert stats["total"]["total_tokens"] == 2100
    assert stats["total"]["recorded_cost_usd"] == pytest.approx(0.06)

    # Raw export is rejected cleanly for SQLite-backed Pi Roam sessions.
    raw = cli.run(f"pi-roam://{IDENTITY}", "--format", "raw", "--output", "exports")
    assert raw.returncode == 1


def test_pi_roam_single_dir_override_and_corrupt_worker_isolation(cli):
    single_dir = cli.root / "sources/single-roam"
    seed_instance(single_dir)
    bad_worker = single_dir / "workers" / SECOND_ID / "store.sqlite"
    bad_worker.parent.mkdir(parents=True, exist_ok=True)
    bad_worker.write_bytes(b"corrupt sqlite bytes")
    cli.environment["PI_ROAM_DATA_DIR"] = str(single_dir)

    result = cli.run("--list", "--json", "-d", "36500", "-q", "provider:pi-roam", "--lang", "en")
    assert result.returncode == 0, result.stdout + result.stderr
    document = json.loads(result.stdout)
    assert document["status"] == "partial"
    assert document["failed_providers"] == ["pi-roam"]
    assert {item["id"] for item in document["data"]} == {IDENTITY, f"{IDENTITY}.2"}
