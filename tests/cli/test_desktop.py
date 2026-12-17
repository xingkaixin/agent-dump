import json
import sqlite3

from desktop_fixture import desktop


def test_bad_body_remains_head_readable_and_fails_export(tmp_path, monkeypatch):
    cli, identity = desktop(tmp_path, monkeypatch, "cherry")
    with sqlite3.connect(cli.source) as connection:
        connection.execute("UPDATE agent_session_message SET data = 'invalid' WHERE role = 'assistant'")
    before = cli.fixtures.source_manifest(cli.root)
    head = cli.run(f"cherry://{identity}", "--head", "--lang", "en")
    assert head.returncode == 0, head.stdout + head.stderr
    assert f"- URI: cherry://{identity}" in head.stdout
    result = cli.run(f"cherry://{identity}", "--format", "json,md,print", "--output", "exports", "--lang", "en")
    assert result.returncode == 1, result.stdout + result.stderr
    assert not result.stderr
    reason = "Invalid Cherry Studio message: b-assistant"
    assert result.stdout.count(f"Summary: Failed to read session data.\nDetails:\n  - {reason}\n") == 3
    assert not [path for path in (cli.root / "exports").rglob("*") if path.is_file()]
    assert cli.fixtures.source_manifest(cli.root) == before


def test_deepchat_imgcache_subagent_spawn_and_error_block_facets(tmp_path, monkeypatch):
    cli, identity = desktop(tmp_path, monkeypatch, "deepchat")
    spawn_payload = json.dumps(
        {
            "schemaVersion": 1,
            "kind": "child_agent_result",
            "payload": {"format": "json", "value": {"delegation": {"id": "del-1"}}},
        }
    )
    with sqlite3.connect(cli.source) as connection:
        connection.executescript(
            """
            CREATE TABLE live_delegations (
                delegation_id TEXT PRIMARY KEY,
                parent_session_id TEXT,
                child_session_id TEXT
            );
            INSERT INTO live_delegations VALUES ('del-1', 'deepchat-contract', 'child-session-1');
            """
        )
        connection.execute(
            "INSERT INTO deepchat_assistant_blocks (message_id, block_index, block_type, status, "
            "text_content, image_mime_type, extra_json, updated_at) VALUES (?, ?, ?, ?, ?, ?, ?, ?)",
            (
                "assistant-1",
                1,
                "image",
                "success",
                "",
                "image/png",
                json.dumps({"imageData": "imgcache://img_123.png"}),
                1768478402000,
            ),
        )
        connection.execute(
            "INSERT INTO deepchat_assistant_blocks (message_id, block_index, block_type, status, "
            "tool_call_id, tool_name, tool_params, tool_response, updated_at) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?)",
            (
                "assistant-1",
                2,
                "tool_call",
                "success",
                "call-spawn",
                "deepchat_subagents",
                json.dumps({"operation": "spawn"}),
                spawn_payload,
                1768478403000,
            ),
        )
        connection.execute(
            "INSERT INTO deepchat_assistant_blocks (message_id, block_index, block_type, status, "
            "text_content, extra_json, updated_at) VALUES (?, ?, ?, ?, ?, ?, ?)",
            (
                "assistant-1",
                3,
                "error",
                "error",
                "",
                json.dumps({"timestamp": 1768478404000, "message": "Upstream timeout"}),
                1768478404000,
            ),
        )

    before = cli.fixtures.source_manifest(cli.root)
    result = cli.run(f"deepchat://{identity}", "--format", "json", "--output", "exports", "--lang", "en")
    assert result.returncode == 0, result.stdout + result.stderr
    exported = json.loads((cli.root / f"exports/deepchat/{identity}.json").read_text())
    assistant = exported["messages"][1]
    assert assistant["subagent_id"] == "child-session-1"
    assert assistant["metadata"]["error"] == "Upstream timeout"
    assert assistant["parts"][1] == {
        "type": "text",
        "text": "Attachment: imgcache://img_123.png",
        "time_created": 1768478402000,
    }
    assert assistant["parts"][2]["subagent_id"] == "child-session-1"
    assert assistant["parts"][3]["text"] == "[Error] Upstream timeout"

    for query in ("provider:deepchat has:subagent", "provider:deepchat has:error"):
        listed = cli.run("--list", "--json", "-d", "36500", "-q", query, "--lang", "en")
        assert listed.returncode == 0, listed.stdout + listed.stderr
        assert [item["id"] for item in json.loads(listed.stdout)["data"]] == [identity]

    assert cli.fixtures.source_manifest(cli.root) == before
