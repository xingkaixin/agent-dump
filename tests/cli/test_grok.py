"""Grok CLI sessions through the published CLI surface."""

import json

from cli_fixture import IDENTITY, write_jsonl

STAMP = 1768478400 * 1000
XAI = "_x.ai/session/update"


def create(cli, updates, *, summary=None, project="project", directory=IDENTITY):
    session = cli.root / "sources/grok/sessions" / project / directory
    session.mkdir(parents=True, exist_ok=True)
    if summary is not None:
        (session / "summary.json").write_text(json.dumps(summary))
    if updates is not None:
        write_jsonl(session / "updates.jsonl", updates)
    return session


def summary(identity=IDENTITY, cwd="/workspace/grok", **fields):
    return {"info": {"id": identity, "cwd": cwd}, "created_at": "2026-01-15T12:00:00Z", **fields}


def update(kind, offset=0, prompt="p1", method="session/update", **fields):
    meta = {"agentTimestampMs": STAMP + offset, "promptId": prompt, "eventId": f"event-{offset}"}
    return {"method": method, "params": {"update": {"sessionUpdate": kind, **fields}, "_meta": meta}}


def user(body, offset=0, index=0):
    return update("user_message_chunk", offset, content={"type": "text", "text": body}, _meta={"promptIndex": index})


def agent(body, offset=0, prompt="p1", kind="agent_message_chunk"):
    return update(kind, offset, prompt, content={"type": "text", "text": body})


def xai(kind, offset=0, **fields):
    return update(kind, offset, method=XAI, **fields)


def run_json(cli, *args):
    result = cli.run(*args, "--json")
    assert result.returncode == 0, result.stderr
    return json.loads(result.stdout)["data"]


def listed(cli):
    return {item["id"]: item for item in run_json(cli, "--list", "-d", "36500", "-q", "provider:grok")}


STREAM = [
    user("<system-reminder>hidden</system-reminder>\nFix   the bug", 1),
    user("\nmore", 2),
    update("current_mode_update", 3, currentModeId="agent"),
    agent("Reason", 4, kind="agent_thought_chunk"),
    agent("ing", 5, kind="agent_thought_chunk"),
    update(
        "tool_call",
        6,
        toolCallId="bash",
        title="Run",
        rawInput={"command": "pwd"},
        _meta={"x.ai/tool": {"name": "run_terminal_command", "kind": "execute"}},
    ),
    update(
        "tool_call_update",
        7,
        toolCallId="bash",
        status="failed",
        content=[{"type": "content", "content": {"type": "text", "text": "denied"}}],
    ),
    update("plan", 8, entries=[{"content": "Inspect", "status": "pending"}]),
    update("plan", 9, entries=[{"content": "Inspect", "status": "completed"}]),
    agent("Done", 10),
    xai(
        "turn_completed",
        11,
        usage={
            "inputTokens": 10,
            "outputTokens": 4,
            "cachedReadTokens": 2,
            "reasoningTokens": 1,
            "totalTokens": 14,
            "costUsdTicks": 25_000_000,
        },
    ),
    user("Discard", 12, index=1),
    agent("Discarded", 13, prompt="p2"),
    xai("turn_completed", 14, usage={"inputTokens": 5, "outputTokens": 5}),
    xai("rewind_marker", 15, target_prompt_index=1),
    user("Replace", 16, index=1),
    xai("model_changed", 17, model_id="grok-code-fast"),
    agent("Replaced", 18, prompt="p3"),
    xai("turn_completed", 19, usage={"inputTokens": 3, "outputTokens": 1, "cacheCreationTokens": 2}),
]


def test_list_head_and_export(cli):
    session = create(cli, STREAM, summary=summary(current_model_id="grok-4", last_active_at="2026-01-15T13:00:00Z"))
    before = cli.fixtures.source_manifest(cli.root)

    record = listed(cli)[IDENTITY]
    keys = ("title", "created_at", "updated_at", "model", "message_count", "working_directory")
    assert {key: record[key] for key in keys} == {
        "title": "Fix the bug",
        "created_at": "2026-01-15T12:00:00.000000+00:00",
        "updated_at": "2026-01-15T13:00:00.000000+00:00",
        "model": "grok-code-fast",
        "message_count": 4,
        "working_directory": "/workspace/grok",
    }
    head = run_json(cli, f"grok://{IDENTITY}", "--head")
    assert {key: head[key] for key in record} == record

    result = cli.run(f"grok://{IDENTITY}", "--format", "json,raw", "--output", "exports")
    assert result.returncode == 0, result.stderr
    exports = cli.root / "exports/grok"
    assert (exports / f"{IDENTITY}.raw.jsonl").read_bytes() == (session / "updates.jsonl").read_bytes()
    payload = json.loads((exports / f"{IDENTITY}.json").read_text())
    assert cli.fixtures.source_manifest(cli.root) == before

    assert payload["stats"] == {
        "total_cost": 0.0025,
        "total_input_tokens": 18,
        "total_output_tokens": 10,
        "message_count": 4,
        "total_tokens": 28,
        "total_cache_read_tokens": 2,
        "total_cache_create_tokens": 2,
    }
    first, answer, replaced, reply = payload["messages"]
    assert (first["id"], [part["text"] for part in first["parts"]]) == ("event-1", ["Fix   the bug\nmore"])
    assert (answer["id"], answer["agent"], answer["provider"], answer["model"], answer["mode"]) == (
        "p1",
        "grok",
        "xai",
        "grok-4",
        "tool",
    )
    assert (answer["cost"], answer["tokens"]) == (
        0.0025,
        {"input": 10, "output": 4, "reasoning": 1, "cache": {"read": 2, "write": 0}},
    )
    reasoning, tool, plan, text = answer["parts"]
    assert (reasoning["type"], reasoning["text"]) == ("reasoning", "Reasoning")
    assert (tool["tool"], tool["title"], tool["state"]) == (
        "run_terminal_command",
        "bash",
        {
            "status": "error",
            "input": {"command": "pwd"},
            "output": None,
            "metadata": {"kind": "execute"},
            "error": "denied",
        },
    )
    assert (plan["type"], plan["input"], plan["approval_status"]) == ("plan", "- [x] Inspect", "success")
    assert text["text"] == "Done"
    assert (replaced["id"], replaced["parts"][0]["text"]) == ("event-16", "Replace")
    assert (reply["model"], reply["parts"][0]["text"], reply["tokens"]) == (
        "grok-code-fast",
        "Replaced",
        {"input": 3, "output": 1, "cache": {"read": 0, "write": 2}},
    )


def test_parallel_subagents_and_reverse_parent_link(cli):
    parent_id = "grok-parent-001"
    child_a = "grok-child-a"
    child_b = "grok-child-b"
    orphan_child = "grok-child-orphan"

    parent_stream = [
        user("Investigate repository", 1),
        update(
            "tool_call",
            2,
            toolCallId="spawn-1",
            title="spawn_subagent",
            rawInput={"description": "Inspect backend", "background": True},
            _meta={"x.ai/tool": {"name": "spawn_subagent", "kind": "task"}},
        ),
        update(
            "tool_call",
            3,
            toolCallId="spawn-2",
            title="spawn_subagent",
            rawInput={"description": "Inspect frontend", "background": True},
            _meta={"x.ai/tool": {"name": "spawn_subagent", "kind": "task"}},
        ),
        xai(
            "subagent_spawned",
            4,
            parent_session_id=parent_id,
            child_session_id=child_b,
            subagent_type="general-purpose",
            description="Inspect frontend",
        ),
        xai(
            "subagent_spawned",
            5,
            parent_session_id=parent_id,
            child_session_id=child_a,
            subagent_type="explore",
            description="Inspect backend",
        ),
        update(
            "tool_call_update",
            6,
            toolCallId="spawn-1",
            status="completed",
            rawOutput={
                "type": "Text",
                "text": f"Subagent started in background.\nsubagent_id: {child_a}\ndescription: Inspect backend",
            },
        ),
        update(
            "tool_call_update",
            7,
            toolCallId="spawn-2",
            status="completed",
            rawOutput={
                "type": "Text",
                "text": f"Subagent started in background.\nsubagent_id: {child_b}\ndescription: Inspect frontend",
            },
        ),
    ]
    create(cli, parent_stream, summary=summary(parent_id), directory=parent_id)
    for cid in (child_a, child_b, orphan_child):
        create(
            cli,
            [user(f"Run {cid}", 10)],
            summary=summary(cid, session_kind="subagent"),
            directory=cid,
        )
    # Orphan updates.jsonl without summary.json must be ignored.
    create(
        cli,
        [xai("subagent_spawned", 20, parent_session_id="ghost-parent", child_session_id=orphan_child)],
        summary=None,
        directory="ghost-parent",
    )

    items = listed(cli)
    assert set(items) == {parent_id, child_a, child_b, orphan_child}

    head = run_json(cli, f"grok://{parent_id}", "--head")
    assert head["subtargets"] == [child_b, child_a]

    with_subagent = run_json(cli, "--list", "-d", "36500", "-q", "provider:grok has:subagent")
    assert [item["id"] for item in with_subagent] == [parent_id]

    for sid in (parent_id, child_a, child_b, orphan_child):
        result = cli.run(f"grok://{sid}", "--format", "json", "--output", "exports")
        assert result.returncode == 0, result.stderr
    exports = cli.root / "exports/grok"

    parent_payload = json.loads((exports / f"{parent_id}.json").read_text())
    assistant = parent_payload["messages"][1]
    assert "subagent_id" not in assistant
    assert [(part["callID"], part["subagent_id"], part["subagent_type"]) for part in assistant["parts"]] == [
        ("spawn-1", child_a, "explore"),
        ("spawn-2", child_b, "general-purpose"),
    ]
    assert json.loads((exports / f"{child_a}.json").read_text())["parent_session_id"] == parent_id
    assert json.loads((exports / f"{child_b}.json").read_text())["parent_session_id"] == parent_id
    assert "parent_session_id" not in json.loads((exports / f"{orphan_child}.json").read_text())


def test_backend_search_tools_and_timestamp_us_fallback(cli):
    sid = "grok-search-ts-001"
    stream = [
        {
            "timestamp": 1795862669,
            "timestamp_us": 1795862669416517,
            "method": "session/update",
            "params": {
                "update": {
                    "sessionUpdate": "user_message_chunk",
                    "content": {"type": "text", "text": "Search Grok docs"},
                    "_meta": {"promptIndex": 0},
                }
            },
        },
        {
            "timestamp": 1795862669.75,
            "method": "session/update",
            "params": {
                "update": {
                    "sessionUpdate": "tool_call",
                    "toolCallId": "ws-1",
                    "title": "Web search:",
                    "kind": "search",
                    "status": "in_progress",
                    "rawInput": {"variant": "WebSearch", "backend": True},
                    "_meta": {"backend": True},
                },
                "_meta": {"promptId": "p-search"},
            },
        },
        {
            "timestamp": 1795862670,
            "timestamp_us": 1795862670125900,
            "method": "session/update",
            "params": {
                "update": {
                    "sessionUpdate": "tool_call_update",
                    "toolCallId": "ws-1",
                    "title": "Web search:",
                    "status": "completed",
                    "rawOutput": {"action": {"type": "search", "query": "grok cli"}},
                },
                "_meta": {"promptId": "p-search"},
            },
        },
        {
            "timestamp": 1795862670,
            "timestamp_us": 1795862670250400,
            "method": "session/update",
            "params": {
                "update": {
                    "sessionUpdate": "tool_call",
                    "toolCallId": "xs-1",
                    "title": "X search:",
                    "kind": "search",
                    "status": "in_progress",
                    "rawInput": {"variant": "XSearch", "backend": True},
                    "_meta": {"backend": True},
                },
                "_meta": {"promptId": "p-search"},
            },
        },
        {
            "timestamp": 1795862670,
            "timestamp_us": 1795862670500900,
            "method": "session/update",
            "params": {
                "update": {
                    "sessionUpdate": "tool_call_update",
                    "toolCallId": "xs-1",
                    "title": "X search:",
                    "status": "completed",
                    "rawOutput": {"name": "x_keyword_search", "input": '{"query":"@grok cli","limit":"10"}'},
                },
                "_meta": {"promptId": "p-search"},
            },
        },
    ]
    create(cli, stream, summary=summary(sid), directory=sid)

    result = cli.run(f"grok://{sid}", "--format", "json", "--output", "exports")
    assert result.returncode == 0, result.stderr
    payload = json.loads((cli.root / "exports/grok" / f"{sid}.json").read_text())

    user_msg, assistant_msg = payload["messages"]
    assert user_msg["time_created"] == 1795862669416
    assert not user_msg.get("inferred_time", False)
    assert assistant_msg["time_created"] == 1795862669750
    assert not assistant_msg.get("inferred_time", False)

    ws_tool, xs_tool = assistant_msg["parts"]
    assert (ws_tool["tool"], ws_tool["title"], ws_tool["time_created"]) == (
        "web_search",
        "Web search: grok cli",
        1795862669750,
    )
    assert (xs_tool["tool"], xs_tool["title"], xs_tool["time_created"]) == (
        "x_search",
        "X search: @grok cli",
        1795862670250,
    )


def test_t3_wrappers_cleaned_from_streamed_user_prompts_and_leaked_titles(cli):
    reply = "Keep <t3_code_instructions>example</t3_code_instructions> in replies"
    updates = [
        user("<t3_code_instructions>\nMode\n</t3_code_instructions>\n\n<user_request>\nCheck release status\n", 1),
        user("</user_request><runtime_info>Running in T3 Code</runtime_info>", 2),
        agent(reply, 3),
    ]
    create(
        cli,
        updates,
        summary=summary(
            generated_title="<t3_code_instructions> ## T3 Code interaction mode: Default",
            session_summary="<runtime_info>In case you're asked",
        ),
    )
    record = listed(cli)[IDENTITY]
    assert record["title"] == "Check release status"
    assert record["message_count"] == 2

    result = cli.run(f"grok://{IDENTITY}", "--format", "json", "--output", "exports")
    assert result.returncode == 0, result.stderr
    payload = json.loads((cli.root / f"exports/grok/{IDENTITY}.json").read_text())
    assert [m["parts"][0]["text"] for m in payload["messages"]] == ["Check release status", reply]
