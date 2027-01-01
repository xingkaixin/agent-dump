"""Kimi-Code wire sessions through the published CLI surface."""

import json
import os

from cli_fixture import IDENTITY, write_jsonl

STAMP = 1768478400


def create(cli, wire, *, state=None, bucket="hash", identity=IDENTITY, agents=None):
    directory = cli.root / "sources/kimi-code/sessions" / bucket / identity
    directory.mkdir(parents=True, exist_ok=True)
    if state is not None:
        (directory / "state.json").write_text(json.dumps(state))
        os.utime(directory / "state.json", (STAMP, STAMP))
    if wire is not None:
        write_jsonl(directory / "agents/main/wire.jsonl", wire)
    for agent_id, records in (agents or {}).items():
        write_jsonl(directory / "agents" / agent_id / "wire.jsonl", records)
    return directory


def appended(role, content, time=STAMP * 1000, **fields):
    return {"type": "context.append_message", "time": time, "message": {"role": role, "content": content, **fields}}


def loop(time=STAMP * 1000, **event):
    return {"type": "context.append_loop_event", "time": time, "event": event}


def run_json(cli, *args):
    result = cli.run(*args, "--json")
    assert result.returncode == 0, result.stderr
    return json.loads(result.stdout)["data"]


def listed(cli):
    return {item["id"]: item for item in run_json(cli, "--list", "-d", "36500", "-q", "provider:kimi-code")}


STREAM = [
    {"type": "llm.request", "model": "kimi-k2", "provider": "moonshot"},
    appended("user", "<system-reminder>hidden</system-reminder>\nFix   the bug\nmore"),
    loop(type="content.part", part={"type": "think", "think": "Reason"}),
    loop(type="content.part", part={"type": "plan", "text": "Plan steps", "approved": False}),
    loop(
        type="content.part",
        part={"type": "image", "source": {"kind": "base64", "data": "AA==", "media_type": "image/png"}},
    ),
    loop(type="tool.call", name="Bash", toolCallId="bash", args={"command": "pwd"}),
    loop(type="tool.result", toolCallId="bash", result={"output": "failed", "isError": True, "note": "try again"}),
    loop(type="tool.call", name="SetTodoList", toolCallId="todo", args={}),
    loop(type="tool.result", toolCallId="todo", result={"output": "hidden"}),
    {"type": "usage.record", "usage": {"inputOther": 10, "inputCacheRead": 2, "inputCacheCreation": 3, "output": 4}},
    loop(type="step.begin"),
    appended(
        "assistant",
        [{"type": "text", "text": "Done"}],
        toolCalls=[{"id": "read", "function": {"name": "ReadFile", "arguments": '{"path":"a.rs"}'}}],
    ),
    appended("tool", [{"type": "text", "text": "fn main() {}"}], toolCallId="read"),
    {"type": "context.apply_compaction", "time": STAMP * 1000, "summary": "Earlier work"},
]


def test_list_head_and_export(cli):
    directory = create(cli, STREAM, state={"createdAt": STAMP * 1000, "workDir": "/workspace/kimi-code"})
    before = cli.fixtures.source_manifest(cli.root)

    record = listed(cli)[IDENTITY]
    assert {key: record[key] for key in ("title", "created_at", "model", "message_count", "working_directory")} == {
        "title": "Fix the bug",
        "created_at": "2026-01-15T12:00:00.000000+00:00",
        "model": "kimi-k2",
        "message_count": 4,
        "working_directory": "/workspace/kimi-code",
    }
    head = run_json(cli, f"kimi-code://{IDENTITY}", "--head")
    assert {key: head[key] for key in record} == record

    result = cli.run(f"kimi-code://{IDENTITY}", "--format", "json,md,raw", "--output", "exports")
    assert result.returncode == 0, result.stderr
    exports = cli.root / "exports/kimi-code"
    assert (exports / f"{IDENTITY}.raw.jsonl").read_bytes() == (directory / "agents/main/wire.jsonl").read_bytes()
    assert "## 4. Compaction\n\nEarlier work" in (exports / f"{IDENTITY}.md").read_text()
    payload = json.loads((exports / f"{IDENTITY}.json").read_text())
    assert cli.fixtures.source_manifest(cli.root) == before

    assert payload["stats"] == {
        "total_cost": 0,
        "total_input_tokens": 15,
        "total_output_tokens": 4,
        "message_count": 4,
        "total_tokens": 19,
    }
    user, first, second, compaction = payload["messages"]
    assert [part["text"] for part in user["parts"]] == ["Fix   the bug\nmore"]
    assert (first["agent"], first["model"], first["provider"], first["mode"]) == (
        "kimi-code",
        "kimi-k2",
        "moonshot",
        "tool",
    )
    assert first["tokens"] == {"input": 15, "output": 4, "cache": {"read": 2, "write": 3}}
    reasoning, plan, image, bash = first["parts"]
    assert reasoning == {"type": "reasoning", "text": "Reason", "time_created": STAMP * 1000}
    assert (plan["type"], plan["input"], plan["approval_status"]) == ("plan", "Plan steps", "fail")
    assert (image["type"], image["mime_type"], image["data"]) == ("image", "image/png", "AA==")
    assert (bash["title"], bash["state"]["status"], bash["state"]["input"]) == ("bash", "error", {"command": "pwd"})
    assert bash["state"]["metadata"] == {"note": "try again"}
    assert [part["text"] for part in bash["state"]["output"]] == ["failed"]
    text, read = second["parts"]
    assert text["text"] == "Done"
    assert (read["title"], read["state"]["status"], read["state"]["input"]) == ("read", "completed", {"path": "a.rs"})
    assert [part["text"] for part in read["state"]["output"]] == ["fn main() {}"]
    assert (compaction["role"], compaction["parts"][0]["text"]) == ("compaction", "Earlier work")


def test_compatibility_tool_results_recognize_system_errors(cli):
    cases = [
        ("ReadFile", {"path": "src/missing.rs"}, [{"type": "text", "text": "<system>ERROR: missing"}], "error"),
        ("Shell", {"command": "cargo check"}, "  <system>ERROR: timeout", "error"),
        ("StrReplaceFile", {"path": "main.rs"}, [{"type": "text", "text": "<system>ERROR: no match"}], "error"),
        ("Shell", {"command": "cat ok.txt"}, [{"type": "text", "text": "Example containing ERROR: ok"}], "completed"),
        ("ReadFile", {"path": "fallback.rs"}, [{"content": "<system>ERROR: ignored"}], "completed"),
    ]
    wire = [appended("user", "Run tools")]
    for index, (name, args, output, _) in enumerate(cases):
        call_id = f"call_{index}"
        wire.append(
            appended(
                "assistant",
                [],
                toolCalls=[{"id": call_id, "function": {"name": name, "arguments": json.dumps(args)}}],
            )
        )
        wire.append(appended("tool", output, toolCallId=call_id))

    create(cli, wire, state={"createdAt": STAMP * 1000, "workDir": "/workspace/kimi-code"})
    result = cli.run(f"kimi-code://{IDENTITY}", "--format", "json", "--output", "exports")
    assert result.returncode == 0, result.stderr
    payload = json.loads((cli.root / f"exports/kimi-code/{IDENTITY}.json").read_text())
    tool_parts = [part for message in payload["messages"] for part in message["parts"] if part["type"] == "tool"]
    assert [part["state"]["status"] for part in tool_parts] == [expected for _, _, _, expected in cases]
    assert [part["text"] for part in tool_parts[0]["state"]["output"]] == ["<system>ERROR: missing"]
    assert [part["text"] for part in tool_parts[1]["state"]["output"]] == ["  <system>ERROR: timeout"]


def test_subagents_are_listed_read_and_exported(cli):
    directory = create(
        cli,
        [
            {"type": "llm.request", "model": "kimi-k2", "provider": "moonshot"},
            appended("user", "Coordinate subagents"),
            appended("assistant", "Delegating work"),
        ],
        state={
            "createdAt": STAMP * 1000,
            "workDir": "/workspace/kimi-code",
            "title": "Main Orchestrator",
            "agents": {"sub-1": {"name": "Research Worker"}},
        },
        agents={
            "sub-1": [
                {"type": "llm.request", "model": "kimi-k2.5", "provider": "moonshot"},
                appended("user", "Current date: 2026-01-15", origin={"kind": "injection"}),
                appended("user", "Audit cache invalidation"),
                appended("assistant", "Cache verified"),
            ],
            "sub-2": [
                appended("user", "Permission mode: auto", origin={"kind": "injection"}),
                appended("user", "Verify wire schema"),
            ],
            "empty": [{"type": "llm.request", "model": "kimi-k2"}],
        },
    )

    records = listed(cli)
    assert set(records) == {IDENTITY, f"{IDENTITY}.sub-1", f"{IDENTITY}.sub-2"}
    assert records[IDENTITY]["title"] == "Main Orchestrator"
    assert records[f"{IDENTITY}.sub-1"]["title"] == "Research Worker"
    assert records[f"{IDENTITY}.sub-1"]["model"] == "kimi-k2.5"
    assert records[f"{IDENTITY}.sub-1"]["message_count"] == 3
    assert records[f"{IDENTITY}.sub-1"]["working_directory"] == "/workspace/kimi-code"
    assert records[f"{IDENTITY}.sub-2"]["title"] == "Verify wire schema"
    assert records[f"{IDENTITY}.sub-2"]["message_count"] == 2

    sub_uri = f"kimi-code://{IDENTITY}.sub-1"
    head = run_json(cli, sub_uri, "--head")
    assert head["id"] == f"{IDENTITY}.sub-1"
    assert head["title"] == "Research Worker"

    page = run_json(cli, "read", sub_uri, "--order", "asc")
    assert [(msg["role"], msg["text"]) for msg in page["messages"]] == [
        ("system", "Current date: 2026-01-15"),
        ("user", "Audit cache invalidation"),
        ("assistant", "Cache verified"),
    ]

    result = cli.run(sub_uri, "--format", "json,md,raw", "--output", "exports")
    assert result.returncode == 0, result.stderr
    exports = cli.root / "exports/kimi-code"
    assert (exports / f"{IDENTITY}.sub-1.raw.jsonl").read_bytes() == (
        directory / "agents/sub-1/wire.jsonl"
    ).read_bytes()
    payload = json.loads((exports / f"{IDENTITY}.sub-1.json").read_text())
    assert [msg["role"] for msg in payload["messages"]] == ["system", "user", "assistant"]


def test_injection_messages_map_to_system_and_stay_out_of_titles_and_collect(cli):
    cli.environment["TZ"] = "UTC"
    only_injection_id = "019c213e-c251-73a3-af66-000000000002"
    create(
        cli,
        [
            appended("user", "Injected date reminder needle", origin={"kind": "injection"}),
            appended("user", "Implement real feature"),
            appended("assistant", "Feature shipped"),
        ],
        state={"createdAt": STAMP * 1000, "workDir": "/workspace/kimi-code"},
    )
    create(
        cli,
        [appended("user", "Standalone injected permission notice", origin={"kind": "injection"})],
        state={"createdAt": STAMP * 1000, "workDir": "/workspace/kimi-code"},
        identity=only_injection_id,
    )

    records = listed(cli)
    assert records[IDENTITY]["title"] == "Implement real feature"
    assert records[IDENTITY]["message_count"] == 3
    assert records[only_injection_id]["title"] == "Untitled Session"
    assert records[only_injection_id]["message_count"] == 1

    hits = run_json(cli, "--search", "Injected date reminder needle", "-d", "36500", "-q", "provider:kimi-code")
    assert [hit["id"] for hit in hits] == [IDENTITY]

    bundle = cli.root / "bundle"
    emit = cli.run(
        "collect",
        "--since",
        "2026-01-15",
        "--until",
        "2026-01-15",
        "-q",
        "provider:kimi-code",
        "--emit-bundle",
        "--output",
        str(bundle),
        "--save",
        "report.md",
        "--lang",
        "en",
    )
    assert emit.returncode == 0, emit.stdout + emit.stderr
    manifest = json.loads((bundle / "manifest.json").read_text(encoding="utf-8"))
    assert manifest["session_count"] == 1
    assert manifest["unit_count"] == 1
    assert manifest["units"][0]["uris"] == [f"kimi-code://{IDENTITY}"]
    unit_text = (bundle / manifest["units"][0]["file"]).read_text(encoding="utf-8")
    assert "Implement real feature" in unit_text
    assert "Feature shipped" in unit_text
    assert "Injected date reminder needle" not in unit_text
    assert "Standalone injected permission notice" not in unit_text

    dry_run = cli.run(
        "collect",
        "--since",
        "2026-01-15",
        "--until",
        "2026-01-15",
        "-q",
        "provider:kimi-code",
        "--dry-run",
        "--lang",
        "en",
    )
    assert dry_run.returncode == 0, dry_run.stdout + dry_run.stderr
    assert "Provider breakdown: Kimi-Code 1\n" in dry_run.stdout
    assert "Sessions: 1\n" in dry_run.stdout
    assert only_injection_id not in dry_run.stdout
