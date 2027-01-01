"""Claude Code behavior through Python and Rust CLIs on isolated synthetic projects."""

import json
import os
from pathlib import Path
import shutil
import sys

from cli_fixture import IDENTITY, STAMP, write_jsonl


def event(role, content, *, identity="event", **fields):
    return {
        "type": role,
        "uuid": identity,
        "timestamp": STAMP,
        "cwd": "/workspace/claude",
        "version": "1.0",
        "message": {"role": role, "content": content},
        **fields,
    }


def tool(identity="call", name="Read", **fields):
    return {"type": "tool_use", "id": identity, "name": name, "input": {"path": "file.py"}, **fields}


def result(identity="call", content="contents", **fields):
    return {"type": "tool_result", "tool_use_id": identity, "content": content, **fields}


def create(cli, records, *, identity=IDENTITY, project="-workspace-claude"):
    return write_jsonl(cli.root / "sources" / "claude" / "projects" / project / f"{identity}.jsonl", records)


def test_tool_result_is_error_marks_only_that_tool_failed(cli):
    create(
        cli,
        [
            event("assistant", [tool(), tool("other", "Bash")]),
            event("user", [result(content="boom", is_error=True), result("other")]),
        ],
    )
    result_ = cli.run(f"claude://{IDENTITY}", "--format", "json", "--output", "exports")
    assert result_.returncode == 0, result_.stderr
    export = json.loads(next((cli.root / "exports/claudecode").glob("*.json")).read_text())
    states = {part["callID"]: part["state"] for message in export["messages"] for part in message["parts"]}
    assert states["call"]["status"] == "error"
    assert states["other"]["status"] == "completed"


def test_exports_cannot_write_into_claude_sources(cli):
    create(cli, [event("user", "Start")])
    before = cli.fixtures.source_manifest(cli.root)
    result_ = cli.run(f"claude://{IDENTITY}", "--format", "json,md,raw", "--output", str(cli.root / "sources/claude"))
    assert result_.returncode == 1
    assert cli.fixtures.source_manifest(cli.root) == before


def rust_json(cli, *args):
    completed = cli.run(*args, "--lang", "en")
    assert completed.returncode == 0, completed.stdout + completed.stderr
    return completed


def rust_export(cli, identity=IDENTITY):
    shutil.rmtree(cli.root / "exports", ignore_errors=True)
    rust_json(cli, f"claude://{identity}", "--format", "json", "--output", "exports")
    return json.loads(next((cli.root / "exports/claudecode").glob("*.json")).read_text())


def listed(cli):
    document = json.loads(rust_json(cli, "--list", "--json", "-d", "36500", "-q", "provider:claude").stdout)
    return {item["id"]: item for item in document["data"]}


def test_discovery_uses_visible_records_titles_and_subagents(cli):
    later = "2026-01-15T12:05:00+00:00"
    first = event("user", "First prompt  \nsecond line", identity="prompt")
    first.pop("cwd")
    create(
        cli,
        [
            first,
            event("assistant", [tool("spawn", "Agent")], identity="spawn", cwd="/workspace/late"),
            {"type": "ai-title", "aiTitle": "Generated"},
            {"type": "custom-title", "customTitle": "Old name"},
            {"type": "custom-title", "customTitle": "New name\nignored"},
            event("assistant", [{"type": "text", "text": "Done"}], identity="done", timestamp=later),
            {"type": "last-prompt", "timestamp": "2026-01-15T13:00:00+00:00"},
        ],
    )
    create(
        cli,
        [
            *[{"type": "progress", "timestamp": STAMP}] * 20,
            event("user", "Too late for a title"),
        ],
        identity="late-prompt",
    )
    create(
        cli,
        [
            event("user", "<local-command-stdout>ok</local-command-stdout>"),
            event("user", "Hidden", isMeta=True),
            {"type": "progress", "timestamp": STAMP},
        ],
        identity="hidden",
    )
    session = cli.root / "sources/claude/projects/-workspace-claude" / IDENTITY / "subagents"
    for path, meta in [
        (session / "agent-a1.jsonl", {"agentId": "worker", "name": "Worker title", "toolUseId": "spawn"}),
        (session / "workflows/run/agent-a2.jsonl", {"description": "Flow description"}),
        (session / "workflows/run/journal.jsonl", None),
    ]:
        write_jsonl(path, [event("user", "Subagent prompt")])
        if meta:
            path.with_suffix(".meta.json").write_text(json.dumps(meta))

    records = listed(cli)
    assert set(records) == {IDENTITY, "late-prompt", "worker", "a2"}
    parent = records[IDENTITY]
    assert parent["title"] == "New name"
    assert parent["working_directory"] == "/workspace/late"
    assert parent["updated_at"].startswith("2026-01-15T12:05:00")
    assert parent["message_count"] == 3
    assert records["late-prompt"]["title"] == "claude"
    assert records["worker"]["title"] == "Worker title"
    assert records["a2"]["title"] == "Flow description"
    assert rust_export(cli, "worker")["messages"][0]["parts"][0]["text"] == "Subagent prompt"
    spawn = next(message for message in rust_export(cli)["messages"] if message["id"] == "spawn")
    assert spawn["subagent_id"] == "worker"


def test_streamed_request_usage_is_counted_once(cli):
    def assistant(identity, request, content, usage):
        record = event("assistant", content, identity=identity, requestId=request)
        record["message"].update(model="claude-test", usage=usage)
        return record

    create(
        cli,
        [
            event("user", "Start", identity="start"),
            assistant(
                "think",
                "first",
                [{"type": "thinking", "thinking": "Plan"}],
                {"input_tokens": 10, "output_tokens": 1, "cache_read_input_tokens": 5},
            ),
            assistant(
                "todo",
                "first",
                [tool("todo", "TodoWrite")],
                {
                    "input_tokens": 10,
                    "output_tokens": 4,
                    "cache_read_input_tokens": 5,
                    "cache_creation_input_tokens": 2,
                },
            ),
            assistant("read", "second", [tool("read")], {"input_tokens": 1, "output_tokens": 1}),
        ],
    )
    stats = rust_export(cli)["stats"]
    assert (stats["total_input_tokens"], stats["total_output_tokens"]) == (17 + 1, 4 + 1)


def test_created_at_uses_first_timestamped_record(cli):
    create(cli, [{"type": "mode", "mode": "default"}, event("user", "Prompt", timestamp="2026-01-10T08:00:00+00:00")])
    assert listed(cli)[IDENTITY]["created_at"].startswith("2026-01-10T08:00:00")


def test_t3_wrappers_synthetic_model_and_parallel_subagents(cli):
    assistant_reply = "Keep <t3_code_instructions>example</t3_code_instructions> and <runtime_info> in reply"
    unpaired_prompt = "Explain <t3_code_instructions> tag handling"

    def assistant(identity, content, *, model, usage, request=None):
        rec = event("assistant", content, identity=identity)
        if request is not None:
            rec["requestId"] = request
        rec["message"].update(model=model, usage=usage)
        return rec

    create(
        cli,
        [
            event(
                "user",
                "<t3_code_instructions>\nMode\n</t3_code_instructions>\n\n"
                "<user_request>\nCheck Claude hygiene\n</user_request>"
                "<runtime_info>Running in T3 Code</runtime_info>",
                identity="u1",
            ),
            # Empty 0-token <synthetic> record should be skipped completely.
            assistant("syn-empty", [], model="<synthetic>", usage={"input_tokens": 0, "output_tokens": 0}),
            # Visible <synthetic> record keeps text without locking session/message model.
            assistant(
                "syn-visible",
                [{"type": "text", "text": "No response requested."}],
                model="<synthetic>",
                usage={"input_tokens": 0, "output_tokens": 0},
            ),
            # Parallel subagent spawns on one assistant message must not clobber each other.
            assistant(
                "parallel",
                [tool("call-1", "Agent"), tool("call-2", "Agent")],
                model="claude-sonnet-4-5",
                usage={"input_tokens": 100, "output_tokens": 20},
                request="req-1",
            ),
            event("user", unpaired_prompt, identity="u2"),
            assistant(
                "reply",
                [{"type": "text", "text": assistant_reply}],
                model="claude-sonnet-4-5",
                usage={"input_tokens": 50, "output_tokens": 10},
                request="req-2",
            ),
        ],
    )
    subagents = cli.root / "sources/claude/projects/-workspace-claude" / IDENTITY / "subagents"
    for name, meta in [
        ("agent-w1.jsonl", {"agentId": "worker-1", "toolUseId": "call-1"}),
        ("agent-w2.jsonl", {"agentId": "worker-2", "toolUseId": "call-2"}),
    ]:
        path = subagents / name
        write_jsonl(path, [event("user", "Child work")])
        path.with_suffix(".meta.json").write_text(json.dumps(meta))

    records = listed(cli)
    parent = records[IDENTITY]
    assert parent["title"] == "Check Claude hygiene"
    assert parent["model"] == "claude-sonnet-4-5"
    assert parent["message_count"] == 5

    # Facet filtering must not see <synthetic>, and must see subagent + real model.
    synth_hits = json.loads(
        rust_json(cli, "--list", "--json", "-d", "36500", "-q", "provider:claude model:synthetic").stdout
    )["data"]
    assert synth_hits == []
    sub_hits = json.loads(
        rust_json(cli, "--list", "--json", "-d", "36500", "-q", "provider:claude has:subagent").stdout
    )["data"]
    assert [item["id"] for item in sub_hits] == [IDENTITY]

    exported = rust_export(cli)
    messages = exported["messages"]
    assert len(messages) == 5
    assert messages[0]["parts"][0]["text"] == "Check Claude hygiene"
    assert messages[1]["parts"][0]["text"] == "No response requested."
    assert messages[1]["model"] is None
    parallel = messages[2]
    assert "subagent_id" not in parallel
    assert [part["subagent_id"] for part in parallel["parts"]] == ["worker-1", "worker-2"]
    assert messages[3]["parts"][0]["text"] == unpaired_prompt
    assert messages[4]["parts"][0]["text"] == assistant_reply


def test_claude_config_dir_projects_suffix_and_config_dirs_multi_root(cli):
    dir_a = cli.root / "extra-claude-a"
    dir_b_projects = cli.root / "extra-claude-b" / "projects"
    write_jsonl(dir_a / "projects/-p/only-a.jsonl", [event("user", "From root A")])
    write_jsonl(dir_a / "projects/-p/dup.jsonl", [event("user", "Duplicate from A")])
    write_jsonl(dir_a / "projects/-p/journal.jsonl", [event("user", "Ignored journal")])
    write_jsonl(dir_a / "projects/-p/only-a/subagents/journal.jsonl", [event("user", "Ignored subagent journal")])
    write_jsonl(dir_b_projects / "-p/only-b.jsonl", [event("user", "From root B")])
    write_jsonl(dir_b_projects / "-p/dup.jsonl", [event("user", "Duplicate from B")])

    # 1. CLAUDE_CONFIG_DIR already ending in /projects works directly.
    cli.environment["CLAUDE_CONFIG_DIR"] = str(dir_b_projects)
    records_b = listed(cli)
    assert set(records_b) == {"only-b", "dup"}
    assert records_b["dup"]["title"] == "Duplicate from B"

    # 2. CLAUDE_CONFIG_DIRS takes precedence over CLAUDE_CONFIG_DIR and deduplicates IDs cleanly.
    cli.environment["CLAUDE_CONFIG_DIRS"] = os.pathsep.join([str(dir_a), str(dir_b_projects)])
    records_both = listed(cli)
    assert set(records_both) == {"only-a", "only-b", "dup"}
    assert records_both["dup"]["title"] == "Duplicate from A"
    head_dup = json.loads(rust_json(cli, "claude://dup", "--head", "--json").stdout)["data"]
    assert head_dup["title"] == "Duplicate from A"

    providers = json.loads(rust_json(cli, "--providers", "--json").stdout)["data"]
    claude_provider = next(item for item in providers if item["provider"] == "claudecode")
    root_paths = [root["path"] for root in claude_provider["search_roots"]]
    assert str(dir_a / "projects") in root_paths
    assert str(dir_b_projects) in root_paths


def test_claude_default_multi_root_and_desktop_sidecar_invalidation(cli):
    cli.environment.pop("CLAUDE_CONFIG_DIR", None)
    cli.environment.pop("CLAUDE_CONFIG_DIRS", None)
    home = Path(cli.environment["HOME"])
    xdg = Path(cli.environment["XDG_CONFIG_HOME"])

    write_jsonl(home / ".claude/projects/-p/s-primary.jsonl", [event("user", "Primary prompt")])
    write_jsonl(home / ".claude-work/projects/-p/s-sibling.jsonl", [event("user", "Sibling prompt")])
    write_jsonl(xdg / "claude/projects/-p/s-xdg.jsonl", [event("user", "XDG prompt")])

    expected = {"s-primary", "s-sibling", "s-xdg"}
    sidecar = None
    if sys.platform == "darwin":
        ws = home / "Library/Application Support/Claude/local-agent-mode-sessions/org/ws"
        write_jsonl(
            ws / "local_demo/.claude/projects/-p/s-desktop.jsonl",
            [event("user", "Desktop fallback prompt")],
        )
        sidecar = ws / "local_demo.json"
        sidecar.write_text(
            json.dumps({"sessionId": "local_demo", "cliSessionId": "s-desktop", "title": "Initial Cowork"}),
            encoding="utf-8",
        )
        expected.add("s-desktop")

    records = listed(cli)
    assert set(records) == expected

    if sidecar is not None:
        assert records["s-desktop"]["title"] == "Initial Cowork"
        sidecar.write_text(
            json.dumps({"sessionId": "local_demo", "cliSessionId": "s-desktop", "title": "Renamed Cowork Title"}),
            encoding="utf-8",
        )
        stat = sidecar.stat()
        os.utime(sidecar, (stat.st_atime, stat.st_mtime + 5))
        refreshed = listed(cli)
        assert refreshed["s-desktop"]["title"] == "Renamed Cowork Title"
