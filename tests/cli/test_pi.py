"""Pi sessions: context_edit, usage.reasoning, codemode, and stopReason errors."""

import json

from cli_fixture import IDENTITY, STAMP, write_jsonl

STEM = f"2026-01-15T12-00-00-000Z_{IDENTITY}"


def message(role, content=None, *, identity=None, parent=None, **fields):
    tree = {} if identity is None else {"id": identity, "parentId": parent}
    return {"type": "message", **tree, "timestamp": STAMP, "message": {"role": role, "content": content, **fields}}


def create(sessions, identity, records, *, name=STEM):
    header = {"type": "session", "version": 3, "id": identity, "cwd": "/workspace/pi", "timestamp": STAMP}
    return write_jsonl(sessions / "--workspace-pi--" / f"{name}.jsonl", [header, *records])


def listed(cli, query="provider:pi"):
    listing = cli.run("--list", "-d", "36500", "-q", query, "--json")
    assert listing.returncode == 0, listing.stderr
    return {item["id"]: item for item in json.loads(listing.stdout)["data"]}


def test_pi_context_edit_reasoning_codemode_and_stop_error(cli):
    sessions = cli.root / "sources/pi/agent/sessions"
    create(
        sessions,
        IDENTITY,
        [
            message("user", "Original prompt", identity="u1"),
            message(
                "assistant",
                [{"type": "toolCall", "id": "pruned-call", "name": "edit", "arguments": {"path": "pruned.rs"}}],
                identity="pruned-a",
                parent="u1",
                model="gemini-3.8-flash",
                usage={
                    "input": -100,
                    "output": 200,
                    "cacheRead": 1400,
                    "cacheWrite": 0,
                    "reasoning": 200,
                    "totalTokens": 1500,
                    "cost": {"total": 0.012},
                },
            ),
            message(
                "toolResult",
                [{"type": "text", "text": "stale result"}],
                identity="orphan-r",
                parent="pruned-a",
                toolCallId="pruned-call",
                toolName="edit",
                isError=False,
            ),
            {
                "type": "context_edit",
                "id": "ce-prune",
                "parentId": "orphan-r",
                "timestamp": STAMP,
                "targetId": "pruned-a",
                "replacement": None,
            },
            message(
                "assistant",
                [{"type": "toolCall", "id": "cm1", "name": "codemode", "arguments": {"code": "await tools.read()"}}],
                identity="a1",
                parent="ce-prune",
                model="gpt-5.4",
                usage={
                    "input": 1000,
                    "output": 226,
                    "cacheRead": 0,
                    "cacheWrite": 0,
                    "reasoning": 78,
                    "totalTokens": 1226,
                    "cost": {"total": 0.02},
                },
            ),
            message(
                "toolResult",
                [{"type": "text", "text": "Script completed"}],
                identity="r1",
                parent="a1",
                toolCallId="cm1",
                toolName="codemode",
                isError=False,
                details={
                    "calls": [
                        {
                            "id": "cm1/1",
                            "name": "write",
                            "args": '{"path":"docs/notes.md","content":"truncated...',
                            "status": "ok",
                            "durationMs": 2.5,
                        }
                    ]
                },
                nestedCalls={
                    "complete": True,
                    "calls": [{"id": "cm1/1", "name": "write", "status": "ok", "argumentsBytes": 4096}],
                },
            ),
            message(
                "assistant",
                [],
                identity="err1",
                parent="r1",
                model="gemini-4-neon",
                stopReason="error",
                errorMessage="429 Rate limit exceeded",
                usage={
                    "input": 0,
                    "output": 0,
                    "cacheRead": 0,
                    "cacheWrite": 0,
                    "totalTokens": 0,
                    "cost": {"total": 0},
                },
            ),
            {
                "type": "context_edit",
                "id": "ce-u1",
                "parentId": "err1",
                "timestamp": STAMP,
                "targetId": "u1",
                "replacement": "Edited Pi prompt",
            },
        ],
    )

    items = listed(cli)
    record = items[IDENTITY]
    assert (record["uri"], record["title"], record["message_count"]) == (
        f"pi://{IDENTITY}",
        "Edited Pi prompt",
        3,
    )

    assert IDENTITY in listed(cli, "provider:pi has:error")
    assert IDENTITY in listed(cli, "provider:pi file:docs/notes.md")
    assert IDENTITY not in listed(cli, "provider:pi file:pruned.rs")

    exported = cli.run(record["uri"], "--format", "json", "--output", "exports")
    assert exported.returncode == 0, exported.stderr
    payload = json.loads((cli.root / "exports/pi" / f"{IDENTITY}.json").read_text())

    assert payload["title"] == "Edited Pi prompt"
    assert payload["stats"]["message_count"] == 3
    assert payload["stats"]["total_input_tokens"] == 2300
    assert payload["stats"]["total_output_tokens"] == 426
    assert payload["stats"]["total_tokens"] == 2726
    assert payload["stats"]["total_cost"] == 0.032

    user, assistant, terminal_error = payload["messages"]
    assert user["parts"][0]["text"] == "Edited Pi prompt"
    assert assistant["tokens"]["output"] == 148
    assert assistant["tokens"]["reasoning"] == 78
    assert [part["tool"] for part in assistant["parts"]] == ["codemode", "write"]
    assert assistant["parts"][1]["state"]["arguments"] == {"path": "docs/notes.md"}
    assert assistant["parts"][1]["state"]["metadata"] == {"durationMs": 2.5, "argumentsBytes": 4096}
    assert terminal_error["parts"][0]["text"] == "429 Rate limit exceeded"
    assert terminal_error["metadata"]["error"] == "429 Rate limit exceeded"


def test_pi_cost_provenance_and_leading_session_header_guard(cli):
    sessions = cli.root / "sources/pi/agent/sessions"
    write_jsonl(
        sessions / "--workspace-pi--" / "non-session-subagent.jsonl",
        [
            message("user", "Embedded transcript", identity="u0"),
            {"type": "session", "version": 3, "id": "embedded-non-session", "cwd": "/workspace/pi", "timestamp": STAMP},
            message("assistant", [{"type": "text", "text": "Should not match"}], identity="a0", parent="u0"),
        ],
    )
    create(
        sessions,
        IDENTITY,
        [
            message("user", "Compare cost provenance", identity="u1"),
            message(
                "assistant",
                [{"type": "text", "text": "Provider billed"}],
                identity="a1",
                parent="u1",
                model="model-billed",
                usage={
                    "input": 100,
                    "output": 40,
                    "totalTokens": 140,
                    "cost": {"total": 0.02, "totalFromProvider": True},
                },
            ),
            message(
                "assistant",
                [{"type": "text", "text": "Provider zero"}],
                identity="a2",
                parent="a1",
                model="model-free",
                usage={"input": 80, "output": 20, "totalTokens": 100, "cost": {"total": 0, "totalFromProvider": True}},
            ),
            message(
                "assistant",
                [{"type": "text", "text": "Local estimate"}],
                identity="a3",
                parent="a2",
                model="model-estimated",
                usage={
                    "input": 300,
                    "output": 60,
                    "totalTokens": 360,
                    "cost": {"total": 0.15, "totalFromProvider": False},
                },
            ),
        ],
    )

    items = listed(cli)
    assert set(items) == {IDENTITY}

    stats = cli.run("stats", "--json", "-d", "36500", "--group-by", "model", "-q", "provider:pi", "--lang", "en")
    assert stats.returncode == 0, stats.stdout + stats.stderr
    data = json.loads(stats.stdout)["data"]
    assert data["total"]["recorded_cost_usd"] == 0.02

    groups = {row["key"]: row for row in data["groups"]}
    assert groups["model-billed"]["recorded_cost_usd"] == 0.02
    assert groups["model-billed"]["priced_sessions"] == 1
    assert groups["model-free"]["recorded_cost_usd"] == 0.0
    assert groups["model-free"]["priced_sessions"] == 1
    assert groups["model-estimated"]["recorded_cost_usd"] is None
    assert groups["model-estimated"]["priced_sessions"] == 0
    assert groups["model-estimated"]["unpriced_sessions"] == 1
