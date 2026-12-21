import json
import os
from pathlib import Path
import sqlite3
import sys
import time

from cli_fixture import make_cli
from desktop_fixture import NOW
import pytest


def put(cli, key, value):
    with sqlite3.connect(cli.source) as conn:
        conn.execute("INSERT OR REPLACE INTO cursorDiskKV VALUES (?, ?)", (key, json.dumps(value, ensure_ascii=False)))


def put_workspace(cli, folder_name, folder_uri, composer_ids):
    workspace_dir = cli.source.parent.parent / "workspaceStorage" / folder_name
    workspace_dir.mkdir(parents=True, exist_ok=True)
    (workspace_dir / "workspace.json").write_text(json.dumps({"folder": folder_uri}), encoding="utf-8")
    with sqlite3.connect(workspace_dir / "state.vscdb") as conn:
        conn.execute("CREATE TABLE IF NOT EXISTS ItemTable (key TEXT PRIMARY KEY, value TEXT)")
        payload = {"allComposers": [{"composerId": cid} for cid in composer_ids]}
        conn.execute(
            "INSERT OR REPLACE INTO ItemTable VALUES (?, ?)",
            ("composer.composerData", json.dumps(payload, ensure_ascii=False)),
        )


def cursor(tmp_path, monkeypatch):
    cli = make_cli(tmp_path, monkeypatch)
    home = tmp_path / "sources" / "cursor-home"
    cli.environment.update(
        HOME=str(home),
        USERPROFILE=str(home),
        APPDATA=str(home / "AppData/Roaming"),
        XDG_CONFIG_HOME=str(home / ".config"),
    )
    base = (
        "Library/Application Support"
        if sys.platform == "darwin"
        else "AppData/Roaming"
        if os.name == "nt"
        else ".config"
    )
    cli.source = home / base / "Cursor/User/globalStorage/state.vscdb"
    cli.source.parent.mkdir(parents=True)
    with sqlite3.connect(cli.source) as conn:
        conn.execute("CREATE TABLE cursorDiskKV (key TEXT PRIMARY KEY, value TEXT)")
    put(
        cli,
        "composerData:parent",
        {
            "composerId": "parent",
            "name": "  Cursor contract  ",
            "createdAt": NOW,
            "updatedAt": NOW + 1000,
            "usageData": {"contextTokensUsed": 90, "contextTokenLimit": 100, "contextUsagePercent": 90},
        },
    )
    put(
        cli,
        "bubbleId:parent:a-user",
        {
            "type": 1,
            "requestId": "request-parent",
            "text": "prompt",
            "modelInfo": {"modelName": "default"},
            "timingInfo": {"clientRpcSendTime": NOW},
        },
    )
    put(
        cli,
        "bubbleId:parent:b-answer",
        {
            "type": 2,
            "text": "answer",
            "tokenCount": {"inputTokens": 10, "outputTokens": 5},
            "timingInfo": {"clientRpcSendTime": NOW + 1000},
        },
    )
    return cli


@pytest.mark.parametrize(
    ("formats", "rejected"),
    [("json,markdown", ["markdown"])],
)
def test_cursor_rejects_unsupported_format_combinations(tmp_path, monkeypatch, formats, rejected):
    cli = cursor(tmp_path, monkeypatch)
    before = cli.fixtures.source_manifest(cli.root)
    result = cli.run("cursor://request-parent", "--format", formats, "--output", "exports", "--lang", "en")
    assert result.returncode == 1, result.stdout + result.stderr
    assert not result.stderr
    assert result.stdout.splitlines()[:4] == [
        "Diagnostic",
        "Summary: The current request uses an export capability Cursor does not support.",
        f"Capability gap: Cursor supports only json, html, print; requested {','.join(rejected)}",
        "Next steps:",
    ]
    assert f"  - Remove {', '.join(f'`{item}`' for item in rejected)} and use a supported format." in result.stdout
    assert not (cli.root / "exports").exists()
    assert cli.fixtures.source_manifest(cli.root) == before


def test_cursor_discovery_window_fallback_subagents_and_workspace_precedence(tmp_path, monkeypatch):
    cli = cursor(tmp_path, monkeypatch)
    now_ms = int(time.time() * 1000)
    recent_ms = now_ms - 86_400 * 1000
    stale_ms = now_ms - 30 * 86_400 * 1000

    # Replace default fixture row with controlled test composers.
    with sqlite3.connect(cli.source) as conn:
        conn.execute("DELETE FROM cursorDiskKV")

    # 1. Old createdAt, recent updatedAt, fallback title + model from bubbles,
    #    present in two workspace folders (higher file_name must win).
    put(
        cli,
        "composerData:recent-updated",
        {
            "composerId": "recent-updated",
            "createdAt": stale_ms,
            "updatedAt": recent_ms,
        },
    )
    put(
        cli,
        "bubbleId:recent-updated:01",
        {"type": 2, "text": "", "modelInfo": {"modelName": "claude-3-7-sonnet"}},
    )
    put(
        cli,
        "bubbleId:recent-updated:02",
        {"type": 1, "text": "Fallback prompt title\nsecond line"},
    )
    put(
        cli,
        "bubbleId:recent-updated:03",
        {"type": 2, "text": "Assistant answer"},
    )

    # 2. Recent createdAt, zero bubbles, non-empty subagentInfos object -> kept.
    put(
        cli,
        "composerData:subagent-only",
        {
            "composerId": "subagent-only",
            "name": "Subagent Host",
            "createdAt": recent_ms,
            "subagentInfos": [{"id": "sub-1", "nickname": "helper"}],
        },
    )

    # 3. Stale session -> filtered out by Window::Updated(7).
    put(
        cli,
        "composerData:stale-session",
        {
            "composerId": "stale-session",
            "name": "Stale Session",
            "createdAt": stale_ms,
            "updatedAt": stale_ms,
        },
    )
    put(cli, "bubbleId:stale-session:01", {"type": 1, "text": "old prompt"})

    # 4. Empty create_plan (cleaned plan text is empty) -> dropped.
    put(
        cli,
        "composerData:empty-plan",
        {"composerId": "empty-plan", "createdAt": recent_ms},
    )
    put(
        cli,
        "bubbleId:empty-plan:01",
        {
            "type": 2,
            "text": "",
            "toolFormerData": {
                "name": "create_plan",
                "params": '{"plan":"<system-reminder>only tag</system-reminder>"}',
            },
        },
    )

    put_workspace(cli, "a-older", "file:///project/older", ["recent-updated", "subagent-only"])
    put_workspace(cli, "b-newer", "file:///project/newer", ["recent-updated"])

    # Default time-field is updated: keeps recent-updated + subagent-only, drops stale-session & empty-plan.
    listed = cli.run("--list", "-d", "7", "-q", "provider:cursor", "--json")
    assert listed.returncode == 0, listed.stderr
    assert not listed.stderr
    items = {item["id"]: item for item in json.loads(listed.stdout)["data"]}
    assert set(items) == {"recent-updated", "subagent-only"}

    recent_item = items["recent-updated"]
    assert recent_item["title"] == "Fallback prompt title"
    assert recent_item["model"] == "claude-3-7-sonnet"
    assert recent_item["message_count"] == 2
    assert recent_item["working_directory"] == str(Path("/project/newer"))

    subagent_item = items["subagent-only"]
    assert subagent_item["title"] == "Subagent Host"
    assert subagent_item["message_count"] == 0
    assert subagent_item["working_directory"] == str(Path("/project/older"))

    # --time-field created drops recent-updated (created 30d ago) and keeps subagent-only.
    created_listed = cli.run("--list", "-d", "7", "--time-field", "created", "-q", "provider:cursor", "--json")
    assert created_listed.returncode == 0, created_listed.stderr
    created_ids = [item["id"] for item in json.loads(created_listed.stdout)["data"]]
    assert created_ids == ["subagent-only"]
