"""OpenCode V2 authoritative rows, visible messages and outer decoding failures."""

import json
import sqlite3

from opencode_fixtures import insert_message
import pytest
from sqlite_fixture import create_v2


@pytest.fixture
def database(cli, monkeypatch):
    return create_v2(cli, monkeypatch)


def test_v2_lists_visible_messages_and_full_token_totals(cli, database):
    with sqlite3.connect(database) as connection:
        connection.execute(
            "UPDATE session_v2 SET title = NULL, tokens_reasoning = 2, tokens_cache_read = 8, tokens_cache_write = 1"
        )
        insert_message(connection, "idle", {"outcome": "succeeded"}, seq=3)
    listing = cli.run("--list", "-d", "36500", "-q", "provider:opencode", "--lang", "en")
    assert listing.returncode == 0, listing.stderr
    assert "OpenCode V2 prompt" in listing.stdout
    assert "msgs=2" in listing.stdout
    result = cli.run("opencode://ses_v2", "--format", "json", "--output", "exports", "--lang", "en")
    assert result.returncode == 0, result.stderr
    data = json.loads((cli.root / "exports/opencode/ses_v2.json").read_text())
    assert data["title"] == "OpenCode V2 prompt"
    assert [message["id"] for message in data["messages"]] == ["msg_1", "msg_2"]
    assert data["stats"] == {
        "total_cost": 0.5,
        "total_input_tokens": 109,
        "total_output_tokens": 22,
        "message_count": 2,
        "total_tokens": 131,
    }


def _tool_content(name: str, *, status: str = "completed", **state):
    return {"type": "tool", "id": f"call_{name}", "name": name, "state": {"status": status, **state}}


def test_v2_links_only_unambiguous_task_and_subagent_children(cli, database):
    cases = [
        ([_tool_content("task", metadata={"sessionId": "child_a"})], "child_a"),
        ([_tool_content("task", metadata={"sessionID": "child_b"})], "child_b"),
        ([_tool_content("subagent", metadata={"sessionId": "child_c"})], "child_c"),
        (
            [
                _tool_content("task", metadata={"sessionId": "child_d"}),
                _tool_content("subagent", metadata={"sessionID": "child_d"}),
            ],
            "child_d",
        ),
        (
            [
                _tool_content("task", metadata={"sessionId": "child_e"}),
                _tool_content("task", metadata={"sessionId": "child_f"}),
            ],
            None,
        ),
        ([_tool_content("task", metadata={"sessionId": "child_g", "sessionID": "child_h"})], None),
        ([_tool_content("task", metadata={"sessionId": "   "})], None),
        ([_tool_content("read", metadata={"sessionId": "child_i"})], None),
    ]
    with sqlite3.connect(database) as connection:
        for seq, (content, _) in enumerate(cases, start=3):
            insert_message(connection, "assistant", {"content": content}, seq=seq)
    result = cli.run("opencode://ses_v2", "--format", "json", "--output", "exports", "--lang", "en")
    assert result.returncode == 0, result.stderr
    data = json.loads((cli.root / "exports/opencode/ses_v2.json").read_text())
    actual = [message.get("subagent_id") for message in data["messages"][2:]]
    assert actual == [expected for _, expected in cases]


def test_v2_invalid_input_error_marks_tool_failed_without_guessing_other_tools(cli, database):
    error = "Invalid input for tool edit: JSON parsing failed"
    content = [
        _tool_content(
            "invalid",
            input={"tool": "edit", "error": error},
            content=[{"type": "text", "text": "[Old tool result content cleared]"}],
        ),
        _tool_content(
            "edit",
            input={"error": error},
            content=[{"type": "text", "text": "error mentioned in output"}],
        ),
        _tool_content("invalid", input={"tool": "edit", "error": "   "}, content=[]),
    ]
    with sqlite3.connect(database) as connection:
        insert_message(connection, "assistant", {"content": content}, seq=3)
    result = cli.run("opencode://ses_v2", "--format", "json", "--output", "exports", "--lang", "en")
    assert result.returncode == 0, result.stderr
    data = json.loads((cli.root / "exports/opencode/ses_v2.json").read_text())
    invalid_part, edit_part, blank_invalid_part = data["messages"][2]["parts"]
    assert invalid_part["state"]["status"] == "error"
    assert invalid_part["state"]["error"] == error
    assert invalid_part["state"]["output"] == [{"type": "text", "text": "[Old tool result content cleared]"}]
    assert edit_part["state"]["status"] == "completed"
    assert "error" not in edit_part["state"]
    assert blank_invalid_part["state"]["status"] == "completed"
    assert "error" not in blank_invalid_part["state"]


def test_v2_reads_session_part_rows_for_listing_and_export(cli, database):
    with sqlite3.connect(database) as connection:
        connection.executescript("""
            CREATE TABLE session_part (
                message_id TEXT NOT NULL,
                session_id TEXT NOT NULL,
                ordinal INTEGER NOT NULL,
                type TEXT NOT NULL,
                call_id TEXT,
                time_created INTEGER NOT NULL,
                time_updated INTEGER NOT NULL,
                data TEXT NOT NULL,
                PRIMARY KEY (message_id, ordinal)
            );
            CREATE INDEX session_part_session_message_idx
                ON session_part (session_id, message_id, ordinal);
        """)
        connection.execute(
            """INSERT INTO session_v2
                (id, project_id, slug, directory, title, version, summary_files, model,
                 cost, tokens_input, tokens_output, time_created, time_updated)
                VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)""",
            (
                "ses_parts",
                "proj_fixture",
                "parts",
                "/workspace/opencode-v2",
                "Session Part Contract",
                "2.5.1",
                0,
                json.dumps({"id": "gpt-5", "providerID": "openai"}),
                0.0,
                0,
                0,
                1768478405000,
                1768478406000,
            ),
        )
        insert_message(
            connection,
            "assistant",
            {"content": [], "cost": 0},
            seq=10,
            created=1000,
            session_id="ses_parts",
        )
        insert_message(
            connection,
            "model-switched",
            {"model": {"id": "gpt-5"}, "previous": {"id": "gpt-4"}},
            seq=11,
            created=1500,
            session_id="ses_parts",
        )
        parts = [
            ("msg_10", "ses_parts", 2, "text", None, 1300, 1300, {"type": "text", "text": "Part answer"}),
            ("msg_10", "ses_parts", 0, "reasoning", None, 1100, 1100, {"type": "reasoning", "text": "Part thought"}),
            (
                "msg_10",
                "ses_parts",
                1,
                "tool",
                "call_sub",
                1200,
                1200,
                {
                    "type": "tool",
                    "id": "call_sub",
                    "name": "subagent",
                    "time": {"created": 1200},
                    "state": {
                        "status": "completed",
                        "input": {"prompt": "inspect"},
                        "content": [{"type": "text", "text": "ok"}],
                        "metadata": {"sessionID": "child_from_part"},
                    },
                },
            ),
        ]
        connection.executemany(
            "INSERT INTO session_part VALUES (?, ?, ?, ?, ?, ?, ?, ?)",
            [(m, s, o, t, c, tc, tu, json.dumps(d)) for m, s, o, t, c, tc, tu, d in parts],
        )

    listing = cli.run("--list", "-d", "36500", "-q", "provider:opencode", "--lang", "en")
    assert listing.returncode == 0, listing.stderr
    assert "Session Part Contract" in listing.stdout
    assert "OpenCode V2 Contract" in listing.stdout

    result = cli.run("opencode://ses_parts", "--format", "json", "--output", "exports", "--lang", "en")
    assert result.returncode == 0, result.stderr
    data = json.loads((cli.root / "exports/opencode/ses_parts.json").read_text())
    assert data["stats"]["message_count"] == 2
    assistant, switched = data["messages"]
    assert assistant["subagent_id"] == "child_from_part"
    assert [part["type"] for part in assistant["parts"]] == ["reasoning", "tool", "text"]
    assert assistant["parts"][0]["text"] == "Part thought"
    assert assistant["parts"][1]["callID"] == "call_sub"
    assert assistant["parts"][2]["text"] == "Part answer"
    assert switched["role"] == "custom"

    inline = cli.run("opencode://ses_v2", "--format", "json", "--output", "exports", "--lang", "en")
    assert inline.returncode == 0, inline.stderr
    inline_data = json.loads((cli.root / "exports/opencode/ses_v2.json").read_text())
    assert [part["type"] for part in inline_data["messages"][1]["parts"]] == ["reasoning", "text", "tool"]


def test_v2_strips_user_t3_wrappers_and_skips_t3_instruction_notices(cli, database):
    reply = "Keep <t3_code_instructions>example</t3_code_instructions> in reply"
    with sqlite3.connect(database) as connection:
        connection.execute("UPDATE session_v2 SET title = '<t3_code_instructions> ## T3 Code'")
        connection.execute("DELETE FROM session_message")
        insert_message(
            connection,
            "system",
            {
                "metadata": {"notice": "instructions", "instructionSources": ["api/t3-code"]},
                "text": "<runtime_info>T3 Code</runtime_info>",
            },
            seq=1,
        )
        insert_message(
            connection,
            "user",
            {
                "text": "<t3_code_instructions>mode</t3_code_instructions>\n\n"
                "<user_request>\nInspect OpenCode hygiene\n</user_request>"
                "<runtime_info>meta</runtime_info>"
            },
            seq=2,
        )
        insert_message(connection, "assistant", {"content": [{"type": "text", "text": reply}]}, seq=3)

    listing = cli.run("--list", "--json", "-d", "36500", "-q", "provider:opencode", "--lang", "en")
    assert listing.returncode == 0, listing.stderr
    item = json.loads(listing.stdout)["data"][0]
    assert item["title"] == "Inspect OpenCode hygiene"
    assert item["message_count"] == 2

    exported = cli.run("opencode://ses_v2", "--format", "json", "--output", "exports", "--lang", "en")
    assert exported.returncode == 0, exported.stderr
    data = json.loads((cli.root / "exports/opencode/ses_v2.json").read_text())
    assert data["title"] == "Inspect OpenCode hygiene"
    assert [m["parts"][0]["text"] for m in data["messages"]] == ["Inspect OpenCode hygiene", reply]
