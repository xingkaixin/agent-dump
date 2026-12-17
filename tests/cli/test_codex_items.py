"""Codex item_completed reconciliation, MCP naming, agent_message, errors, and fork titles."""

import json

from cli_fixture import IDENTITY, STAMP, header, message, record, write_jsonl


def _event(kind: str, *, stamp: str = STAMP, **fields: object) -> dict[str, object]:
    return {"type": "event_msg", "timestamp": stamp, "payload": {"type": kind, **fields}}


def test_codex_item_completed_exec_reconciliation_and_thread_settings_model(cli):
    cli.write(
        [
            header(IDENTITY, cwd="/work/repo"),
            _event(
                "thread_settings_applied",
                thread_settings={"model": "gpt-6.3-astra"},
            ),
            message("user", "Verify rollout parsing"),
            record(
                "custom_tool_call",
                name="exec",
                call_id="exec-1",
                input="store('fn', `await tools.exec_command({cmd:'unused'})`); await load('fn')();",
            ),
            _event(
                "item_completed",
                item={
                    "type": "CommandExecution",
                    "id": "exec-cmd-1",
                    "command": ["/bin/zsh", "-lc", "cargo check"],
                    "cwd": "file:///work/repo",
                    "status": "completed",
                    "exit_code": 0,
                    "aggregated_output": "ok",
                },
            ),
            _event(
                "item_completed",
                item={
                    "type": "FileChange",
                    "id": "exec-patch-1",
                    "status": "completed",
                    "stdout": "Success",
                    "stderr": "",
                    "changes": {
                        "/work/repo/src/main.rs": {
                            "type": "update",
                            "unified_diff": "@@ -1 +1 @@\n-a\n+b\n",
                            "move_path": None,
                        }
                    },
                },
            ),
            _event(
                "item_completed",
                item={
                    "type": "McpToolCall",
                    "id": "exec-mcp-1",
                    "server": "t3-code",
                    "tool": "preview_open",
                    "arguments": {"url": "https://example.com"},
                    "status": "completed",
                    "result": {"ok": True},
                },
            ),
            _event(
                "item_completed",
                item={
                    "type": "ImageView",
                    "id": "exec-img-1",
                    "path": "file:///tmp/shot%201.png",
                },
            ),
            _event(
                "item_completed",
                item={
                    "type": "CollabAgentToolCall",
                    "id": "collab-1",
                    "tool": "spawn",
                    "status": "completed",
                    "sender_thread_id": IDENTITY,
                    "receiver_thread_ids": [],
                    "agents_states": {"worker": "running"},
                },
            ),
            record(
                "custom_tool_call_output",
                call_id="exec-1",
                output="Script completed\nWall time 0.3 seconds\nOutput:\ndone",
            ),
        ]
    )

    head = cli.run(f"codex://{IDENTITY}", "--head", "--json")
    assert head.returncode == 0, head.stderr
    head_data = json.loads(head.stdout)["data"]
    assert head_data["model"] == "gpt-6.3-astra"

    exported = cli.run(f"codex://{IDENTITY}", "--format", "json", "--output", "exports")
    assert exported.returncode == 0, exported.stderr
    payload = json.loads((cli.root / "exports" / "codex" / f"{IDENTITY}.json").read_text())
    tools = [part for msg in payload["messages"] for part in msg["parts"] if part["type"] == "tool"]
    assert [tool["tool"] for tool in tools] == [
        "bash",
        "patch",
        "t3-code.preview_open",
        "view_image",
        "agents.spawn",
    ]
    assert all(tool["state"]["status"] == "completed" for tool in tools)
    assert tools[0]["state"]["arguments"] == {"cmd": "cargo check", "workdir": "/work/repo"}
    assert tools[1]["state"]["arguments"]["content"][0]["path"] == "/work/repo/src/main.rs"
    assert tools[3]["state"]["arguments"] == {"path": "/tmp/shot 1.png"}


def test_codex_mcp_namespace_errors_agent_message_user_image_and_fork_title(cli):
    parent_id = "019e0000-0000-7000-8000-000000000200"
    fork_id = "019f0000-0000-7000-8000-000000000201"
    cli.write(
        [
            header(IDENTITY, cwd="/work/repo"),
            {
                "type": "response_item",
                "timestamp": STAMP,
                "payload": {
                    "type": "message",
                    "role": "user",
                    "content": [
                        {"type": "input_text", "text": "Inspect this"},
                        {"type": "input_image", "image_url": "data:image/png;base64,iVBORw0KGgo="},
                    ],
                },
            },
            record(
                "custom_tool_call",
                name="exec",
                call_id="exec-mcp",
                input="await tools.mcp__github__search_prs({q: 'fix'});",
            ),
            record(
                "custom_tool_call_output",
                call_id="exec-mcp",
                output='{"output": "bad", "metadata": {"exit_code": 1}}',
            ),
            record(
                "function_call",
                name="exec_command",
                call_id="sh-err",
                arguments='{"cmd": "exit 2"}',
            ),
            record(
                "function_call_output",
                call_id="sh-err",
                output="Exit code: 2\nWall time: 0.1s\nOutput:\nboom",
            ),
            record(
                "agent_message",
                author="/root/reviewer",
                content=[{"type": "input_text", "text": "Message Type: MESSAGE\nPayload:\nLooks good"}],
            ),
        ]
    )

    write_jsonl(
        cli.source.parent / f"rollout-2026-01-15T12-00-00-{fork_id}.jsonl",
        [
            header(fork_id, cwd="/work/repo", forked_from_id=parent_id),
            {
                "type": "turn_context",
                "timestamp": STAMP,
                "payload": {"turn_id": "019e0000-0001-7000-8000-000000000001"},
            },
            message("user", "Replayed parent title"),
            {
                "type": "turn_context",
                "timestamp": STAMP,
                "payload": {"turn_id": "019f0000-0001-7000-8000-000000000001"},
            },
            message("user", "Forked own title"),
        ],
    )

    exported = cli.run(f"codex://{IDENTITY}", "--format", "json", "--output", "exports")
    assert exported.returncode == 0, exported.stderr
    payload = json.loads((cli.root / "exports" / "codex" / f"{IDENTITY}.json").read_text())

    user_parts = payload["messages"][0]["parts"]
    assert user_parts[1]["type"] == "image"
    assert user_parts[1]["mime_type"] == "image/png"

    tools = {part["callID"]: part for msg in payload["messages"] for part in msg["parts"] if part["type"] == "tool"}
    assert tools["exec-mcp"]["tool"] == "github.search_prs"
    assert tools["exec-mcp"]["state"]["status"] == "error"
    assert tools["sh-err"]["state"]["status"] == "error"

    peer = next(msg for msg in payload["messages"] if msg.get("nickname") == "reviewer")
    assert peer["agent"] == "codex"
    assert peer["parts"][0]["text"] == "Looks good"

    fork_head = cli.run(f"codex://{fork_id}", "--head", "--json")
    assert fork_head.returncode == 0, fork_head.stderr
    assert json.loads(fork_head.stdout)["data"]["title"] == "Forked own title"
