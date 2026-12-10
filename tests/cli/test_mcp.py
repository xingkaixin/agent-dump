"""Local stdio MCP server (`agent-dump mcp`) protocol and tool contracts."""

import json
from typing import Any

from cli_fixture import IDENTITY, CliFixture, header, message
import pytest

URI = f"codex://{IDENTITY}"


def mcp_call(
    cli: CliFixture, requests: list[dict[str, Any] | str], *extra_args: str
) -> tuple[int, list[dict[str, Any]], str]:
    lines = [item if isinstance(item, str) else json.dumps(item, ensure_ascii=False) for item in requests]
    stdin = "\n".join(lines) + "\n"
    result = cli.run("mcp", *extra_args, stdin=stdin)
    responses = [json.loads(line) for line in result.stdout.splitlines() if line.strip()]
    return result.returncode, responses, result.stderr


def tool_payload(response: dict[str, Any]) -> tuple[dict[str, Any], bool]:
    result = response["result"]
    content = result["content"]
    assert len(content) == 1 and content[0]["type"] == "text"
    parsed = json.loads(content[0]["text"])
    assert parsed == result["structuredContent"]
    return parsed, result["isError"]


def test_mcp_end_to_end_protocol_and_all_five_tools(cli: CliFixture) -> None:
    cli.write(
        [
            header(),
            message("user", "alpha-mcp-needle first turn"),
            message("assistant", "beta-mcp-needle second turn with details"),
            message("user", "gamma third turn"),
        ]
    )
    before = cli.fixtures.source_manifest(cli.root)

    code, responses, stderr = mcp_call(
        cli,
        [
            {
                "jsonrpc": "2.0",
                "id": 1,
                "method": "initialize",
                "params": {
                    "protocolVersion": "2024-11-05",
                    "capabilities": {},
                    "clientInfo": {"name": "pytest", "version": "1.0"},
                },
            },
            {"jsonrpc": "2.0", "method": "notifications/initialized"},
            {"jsonrpc": "2.0", "id": 2, "method": "ping"},
            {"jsonrpc": "2.0", "id": 3, "method": "tools/list"},
            {
                "jsonrpc": "2.0",
                "id": 4,
                "method": "tools/call",
                "params": {
                    "name": "list_sessions",
                    "arguments": {
                        "days": 36500,
                        "provider": "codex",
                        "path": "/project",
                        "limit": 10,
                    },
                },
            },
            {
                "jsonrpc": "2.0",
                "id": 5,
                "method": "tools/call",
                "params": {
                    "name": "search_sessions",
                    "arguments": {
                        "terms": "alpha-mcp-needle beta-mcp-needle",
                        "days": 36500,
                        "provider": "codex",
                        "locate": True,
                        "limit": 5,
                    },
                },
            },
            {
                "jsonrpc": "2.0",
                "id": 6,
                "method": "tools/call",
                "params": {
                    "name": "head_session",
                    "arguments": {"uri": f"codex://threads/{IDENTITY}"},
                },
            },
            {
                "jsonrpc": "2.0",
                "id": 7,
                "method": "tools/call",
                "params": {
                    "name": "read_session_page",
                    "arguments": {
                        "uri": URI,
                        "limit": 2,
                        "order": "asc",
                    },
                },
            },
        ],
    )
    assert code == 0, stderr
    assert not stderr
    assert len(responses) == 7

    init = responses[0]["result"]
    assert init["protocolVersion"] == "2024-11-05"
    assert init["capabilities"] == {"tools": {}}
    assert init["serverInfo"]["name"] == "agent-dump"
    assert init["serverInfo"]["version"]

    assert responses[1]["id"] == 2 and responses[1]["result"] == {}

    tools = responses[2]["result"]["tools"]
    assert [tool["name"] for tool in tools] == [
        "list_sessions",
        "search_sessions",
        "head_session",
        "read_session_page",
        "get_message_context",
    ]

    listed, is_err = tool_payload(responses[3])
    assert not is_err
    assert listed["schema_version"] == 1 and listed["kind"] == "list" and listed["status"] == "ok"
    assert [item["id"] for item in listed["data"]] == [IDENTITY]
    assert listed["data"][0]["uri"] == URI

    searched, is_err = tool_payload(responses[4])
    assert not is_err
    assert searched["schema_version"] == 1 and searched["kind"] == "search" and searched["status"] == "ok"
    assert len(searched["data"]) == 1
    assert [loc["position"] for loc in searched["data"][0]["locations"]] == [1, 2]
    locator = searched["data"][0]["locations"][1]["locator"]

    headed, is_err = tool_payload(responses[5])
    assert not is_err
    assert headed["schema_version"] == 1 and headed["kind"] == "head" and headed["status"] == "ok"
    assert headed["data"]["uri"] == URI
    assert headed["data"]["message_count"] == 3
    assert "beta-mcp-needle" not in json.dumps(headed)

    page1, is_err = tool_payload(responses[6])
    assert not is_err
    assert page1["schema_version"] == 1 and page1["kind"] == "read" and page1["status"] == "ok"
    assert page1["has_more"] is True
    cursor = page1["data"]["next_cursor"]
    assert cursor
    assert [m["position"] for m in page1["data"]["messages"]] == [1, 2]
    assert page1["data"]["messages"][0]["text_spans"]

    code2, responses2, stderr2 = mcp_call(
        cli,
        [
            {
                "jsonrpc": "2.0",
                "id": 8,
                "method": "tools/call",
                "params": {
                    "name": "read_session_page",
                    "arguments": {"uri": URI, "cursor": cursor},
                },
            },
            {
                "jsonrpc": "2.0",
                "id": 9,
                "method": "tools/call",
                "params": {
                    "name": "get_message_context",
                    "arguments": {"uri": URI, "locator": locator, "before": 1, "after": 0},
                },
            },
        ],
    )
    assert code2 == 0, stderr2
    assert not stderr2

    page2, is_err = tool_payload(responses2[0])
    assert not is_err
    assert page2["has_more"] is False
    assert page2["data"]["next_cursor"] is None
    assert [m["position"] for m in page2["data"]["messages"]] == [3]
    assert page2["data"]["messages"][0]["text"] == "gamma third turn"

    ctx, is_err = tool_payload(responses2[1])
    assert not is_err
    assert ctx["schema_version"] == 1 and ctx["kind"] == "context" and ctx["status"] == "ok"
    assert ctx["data"]["start"] == 1 and ctx["data"]["end"] == 2
    assert [m["position"] for m in ctx["data"]["messages"]] == [1, 2]

    assert cli.fixtures.source_manifest(cli.root) == before


def test_mcp_partial_status_stays_readable_and_hard_errors_set_is_error(cli: CliFixture) -> None:
    records = [header(), message("user", "first"), message("assistant", "second")]
    cli.write(records, suffix=b"{corrupt jsonl line\n")
    database = cli.root / "broken.sqlite"
    database.write_text("not sqlite", encoding="utf-8")
    cli.environment["OPENCODE_DB"] = str(database)
    before = cli.fixtures.source_manifest(cli.root)

    code, responses, stderr = mcp_call(
        cli,
        [
            {
                "jsonrpc": "2.0",
                "id": 1,
                "method": "tools/call",
                "params": {"name": "list_sessions", "arguments": {"days": 36500}},
            },
            {
                "jsonrpc": "2.0",
                "id": 2,
                "method": "tools/call",
                "params": {"name": "read_session_page", "arguments": {"uri": URI, "limit": 1}},
            },
            {
                "jsonrpc": "2.0",
                "id": 3,
                "method": "tools/call",
                "params": {"name": "head_session", "arguments": {"uri": "codex://missing"}},
            },
            {
                "jsonrpc": "2.0",
                "id": 4,
                "method": "tools/call",
                "params": {"name": "head_session", "arguments": {"uri": "not-a-uri"}},
            },
            {
                "jsonrpc": "2.0",
                "id": 5,
                "method": "tools/call",
                "params": {
                    "name": "get_message_context",
                    "arguments": {"uri": URI, "locator": "bad-locator"},
                },
            },
            {
                "jsonrpc": "2.0",
                "id": 6,
                "method": "tools/call",
                "params": {
                    "name": "list_sessions",
                    "arguments": {"days": 36500, "provider": "opencode"},
                },
            },
            "not json at all",
            {"jsonrpc": "2.0", "id": 7, "method": "no/such/method"},
            {"jsonrpc": "2.0", "id": 8, "method": "tools/call", "params": {"name": "unknown_tool"}},
        ],
    )
    assert code == 0
    assert stderr  # Diagnostics must go to stderr, never stdout.
    assert len(responses) == 9

    listed, is_err = tool_payload(responses[0])
    assert not is_err
    assert listed["status"] == "partial"
    assert "opencode" in listed["failed_providers"]

    partial_read, is_err = tool_payload(responses[1])
    assert not is_err
    assert partial_read["status"] == "partial"
    stale_cursor = partial_read["data"]["next_cursor"]
    assert stale_cursor

    missing, is_err = tool_payload(responses[2])
    assert is_err and missing["status"] == "error" and missing["error"] == "session_not_found"

    invalid_uri, is_err = tool_payload(responses[3])
    assert is_err and invalid_uri["status"] == "error" and invalid_uri["error"] == "invalid_uri"

    bad_loc, is_err = tool_payload(responses[4])
    assert is_err and bad_loc["status"] == "error" and bad_loc["error"] == "invalid_locator"

    no_provider, is_err = tool_payload(responses[5])
    assert is_err and no_provider["status"] == "error" and no_provider["error"] == "no_available_provider"

    assert responses[6]["error"]["code"] == -32700
    assert responses[7]["error"]["code"] == -32601
    assert responses[8]["error"]["code"] == -32602
    assert cli.fixtures.source_manifest(cli.root) == before

    # Mutate fixture and verify stale cursor + cursor-exclusivity errors.
    cli.write([*records, message("user", "appended")])
    code2, responses2, _ = mcp_call(
        cli,
        [
            {
                "jsonrpc": "2.0",
                "id": 10,
                "method": "tools/call",
                "params": {
                    "name": "read_session_page",
                    "arguments": {"uri": URI, "cursor": stale_cursor},
                },
            },
            {
                "jsonrpc": "2.0",
                "id": 11,
                "method": "tools/call",
                "params": {
                    "name": "read_session_page",
                    "arguments": {"uri": URI, "cursor": stale_cursor, "limit": 5},
                },
            },
        ],
    )
    assert code2 == 0
    stale, is_err = tool_payload(responses2[0])
    assert is_err and stale["error"] == "stale_cursor"
    exclusive, is_err = tool_payload(responses2[1])
    assert is_err and exclusive["error"] == "invalid_arguments"


@pytest.mark.parametrize(
    ("args", "expected_fragment"),
    [
        (["mcp", "--json"], "--mcp cannot be used with --json."),
        (["mcp", "--list"], "--mcp cannot be used with --list."),
        (["--mcp", "--output", "out"], "--mcp cannot be used with --output."),
        (["mcp", URI], "--mcp cannot be used with session URI."),
        (["mcp", "--days", "7"], "--mcp cannot be used with --days."),
        (["mcp", "--time-field", "created"], "--mcp cannot be used with --time-field."),
        (["mcp", "--frontmatter"], "--mcp cannot be used with --frontmatter."),
        (["mcp", "--readable-names"], "--mcp cannot be used with --readable-names."),
    ],
)
def test_mcp_rejects_incompatible_cli_flags(cli: CliFixture, args: list[str], expected_fragment: str) -> None:
    result = cli.run(*args, "--lang", "en")
    assert result.returncode == 1
    assert not result.stdout
    assert expected_fragment in result.stderr


def test_mcp_flag_and_eof_exit_cleanly(cli: CliFixture) -> None:
    result = cli.run("--mcp", stdin="")
    assert result.returncode == 0
    assert result.stdout == ""
    assert result.stderr == ""
