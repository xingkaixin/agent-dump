"""Deterministic collect --emit-bundle input pack contracts."""

import hashlib
import json
import os
from pathlib import Path
import stat

from cli_fixture import IDENTITY, CliFixture, header, message, reasoning, record, write_jsonl
import pytest
from test_collect import ARGS, only_session

SECOND_IDENTITY = "019c213e-c251-73a3-af66-000000000001"


def _sha256_file(path: Path) -> str:
    return hashlib.sha256(path.read_bytes()).hexdigest()


def test_emit_bundle_slices_multi_day_excludes_non_visible_and_is_deterministic(cli: CliFixture) -> None:
    only_session(cli)
    cli.environment["TZ"] = "Asia/Shanghai"
    cli.write(
        [
            header(timestamp="2025-01-01T00:00:00Z"),
            message("system", "system prompt must not leak", stamp="2026-01-14T08:00:00Z"),
            message("user", "outside before", stamp="2026-01-13T04:00:00Z"),
            message("user", "hello!", stamp="2026-01-14T10:00:00Z"),
            message("user", "day fourteen request", stamp="2026-01-14T15:59:00Z"),
            reasoning("private reasoning text"),
            record("function_call", name="bash", call_id="c1", arguments='{"cmd":"ls"}'),
            record("function_call_output", call_id="c1", output="tool output secret"),
            message("assistant", "day fifteen outcome😺", stamp="2026-01-14T16:01:00Z"),
            message("assistant", "undated answer", stamp="invalid"),
            message("user", "outside after", stamp="2026-01-17T04:00:00Z"),
        ]
    )
    before = cli.fixtures.source_manifest(cli.root)

    bundle_one = cli.root / "bundle-one"
    result = cli.run(
        "collect",
        "--since",
        "2026-01-14",
        "--until",
        "2026-01-16",
        "-q",
        "provider:codex",
        "--emit-bundle",
        "--output",
        str(bundle_one),
        "--save",
        "reports/weekly.md",
        "--lang",
        "en",
    )
    assert result.returncode == 0, result.stdout + result.stderr
    assert result.stdout == f"✅ Collect bundle saved (1 sessions, 2 units): {bundle_one.resolve()}\n"
    assert not (cli.root / "reports" / "weekly.md").exists()

    manifest_path = bundle_one / "manifest.json"
    instructions_path = bundle_one / "INSTRUCTIONS.md"
    assert manifest_path.is_file()
    assert instructions_path.is_file()

    manifest = json.loads(manifest_path.read_text(encoding="utf-8"))
    assert manifest["schema_version"] == 1
    assert manifest["kind"] == "collect_bundle"
    assert manifest["status"] == "ok"
    assert manifest["since"] == "2026-01-14"
    assert manifest["until"] == "2026-01-16"
    assert manifest["timezone"]
    assert manifest["mode"] == "pm"
    assert manifest["report_path"] == str((cli.root / "reports" / "weekly.md").resolve())
    assert manifest["query"] == {
        "providers": ["codex"],
        "path": None,
        "roles": None,
        "keyword": None,
        "limit": None,
    }
    assert manifest["session_count"] == 1
    assert manifest["unit_count"] == 2
    assert manifest["discovery_failed_count"] == 0
    assert manifest["query_read_failed_count"] == 0
    assert manifest["date_read_failed_count"] == 0
    assert manifest["date_read_failed_sessions"] == []

    units = manifest["units"]
    assert [u["date"] for u in units] == ["2026-01-14", "2026-01-15"]
    expected_project = str(Path(f"{cli.root.drive}/project"))
    uri = f"codex://{IDENTITY}"
    unit_texts: dict[str, str] = {}
    for unit in units:
        assert unit["project_directory"] == expected_project
        assert unit["session_count"] == 1
        assert unit["uris"] == [uri]
        unit_file = bundle_one / unit["file"]
        assert unit_file.is_file()
        text = unit_file.read_text(encoding="utf-8")
        assert unit["chars"] == len(text)
        assert unit["sha256"] == _sha256_file(unit_file)
        unit_texts[unit["date"]] = text

    assert "day fourteen request" in unit_texts["2026-01-14"]
    assert "day fifteen outcome😺" not in unit_texts["2026-01-14"]
    assert f"### user ({uri}#msg-" in unit_texts["2026-01-14"]

    assert "day fifteen outcome😺" in unit_texts["2026-01-15"]
    assert "day fourteen request" not in unit_texts["2026-01-15"]
    assert f"### assistant ({uri}#msg-" in unit_texts["2026-01-15"]

    combined = "\n".join(unit_texts.values())
    for forbidden in [
        "system prompt must not leak",
        "outside before",
        "outside after",
        "hello!",
        "private reasoning text",
        "tool output secret",
        "undated answer",
    ]:
        assert forbidden not in combined

    instructions = instructions_path.read_text(encoding="utf-8")
    assert "manifest.json" in instructions
    assert "# 时段工作总结（2026-01-14 ~ 2026-01-16）" in instructions
    assert str((cli.root / "reports" / "weekly.md").resolve()) in instructions

    if os.name != "nt":
        assert stat.S_IMODE(bundle_one.stat().st_mode) == 0o700
        assert stat.S_IMODE((bundle_one / "units").stat().st_mode) == 0o700
        assert stat.S_IMODE(manifest_path.stat().st_mode) == 0o600
        assert stat.S_IMODE(instructions_path.stat().st_mode) == 0o600
        assert stat.S_IMODE((bundle_one / units[0]["file"]).stat().st_mode) == 0o600

    # Second run with --json into another directory must produce byte-identical outputs.
    bundle_two = cli.root / "bundle-two"
    second = cli.run(
        "collect",
        "--since",
        "2026-01-14",
        "--until",
        "2026-01-16",
        "-q",
        "provider:codex",
        "--emit-bundle",
        "--output",
        str(bundle_two),
        "--save",
        "reports/weekly.md",
        "--json",
    )
    assert second.returncode == 0, second.stdout + second.stderr
    summary = json.loads(second.stdout)
    assert summary == {
        "schema_version": 1,
        "kind": "collect_bundle",
        "status": "ok",
        "data": {
            "bundle_dir": str(bundle_two.resolve()),
            "manifest_path": str((bundle_two / "manifest.json").resolve()),
            "instructions_path": str((bundle_two / "INSTRUCTIONS.md").resolve()),
            "report_path": str((cli.root / "reports" / "weekly.md").resolve()),
            "mode": "pm",
            "since": "2026-01-14",
            "until": "2026-01-16",
            "session_count": 1,
            "unit_count": 2,
            "discovery_failed_count": 0,
            "query_read_failed_count": 0,
            "date_read_failed_count": 0,
        },
    }
    assert (bundle_one / "manifest.json").read_bytes() == (bundle_two / "manifest.json").read_bytes()
    assert (bundle_one / "INSTRUCTIONS.md").read_bytes() == (bundle_two / "INSTRUCTIONS.md").read_bytes()
    for unit in units:
        assert (bundle_one / unit["file"]).read_bytes() == (bundle_two / unit["file"]).read_bytes()
    assert cli.fixtures.source_manifest(cli.root) == before


def test_emit_bundle_modes_and_partial_coverage(cli: CliFixture) -> None:
    only_session(cli)
    cli.write([header(), message("user", "first task"), message("assistant", "first done")])
    write_jsonl(
        cli.source.parent / f"rollout-{SECOND_IDENTITY}.jsonl",
        [header(SECOND_IDENTITY), message("user", "second task"), message("assistant", "second done")],
    )

    pm_dir = cli.root / "bundle-pm"
    pm = cli.run(*ARGS, "--emit-bundle", "--output", str(pm_dir), "--collect-mode", "pm", "--json")
    assert pm.returncode == 0, pm.stdout + pm.stderr
    pm_manifest = json.loads((pm_dir / "manifest.json").read_text(encoding="utf-8"))
    assert pm_manifest["mode"] == "pm"
    assert pm_manifest["session_count"] == 2
    assert pm_manifest["unit_count"] == 1
    assert pm_manifest["units"][0]["session_count"] == 2
    assert pm_manifest["units"][0]["uris"] == [f"codex://{IDENTITY}", f"codex://{SECOND_IDENTITY}"]

    insight_dir = cli.root / "bundle-insight"
    insight = cli.run(*ARGS, "--emit-bundle", "--output", str(insight_dir), "--collect-mode", "insight", "--json")
    assert insight.returncode == 0, insight.stdout + insight.stderr
    insight_manifest = json.loads((insight_dir / "manifest.json").read_text(encoding="utf-8"))
    assert insight_manifest["mode"] == "insight"
    assert insight_manifest["session_count"] == 2
    assert insight_manifest["unit_count"] == 2
    assert [u["session_count"] for u in insight_manifest["units"]] == [1, 1]
    assert "# 作者洞察（2026-01-15 ~ 2026-01-15）" in (insight_dir / "INSTRUCTIONS.md").read_text(encoding="utf-8")

    # Simulate a provider discovery failure without scoping out opencode.
    broken_dir = cli.root / "sources" / "broken-opencode"
    broken_dir.mkdir(parents=True, exist_ok=True)
    broken_db = broken_dir / "broken.sqlite"
    broken_db.write_text("not sqlite", encoding="utf-8")
    cli.environment["OPENCODE_DB"] = str(broken_db)
    partial_dir = cli.root / "bundle-partial"
    partial = cli.run(
        "--collect",
        "--since",
        "2026-01-15",
        "--until",
        "2026-01-15",
        "--emit-bundle",
        "--output",
        str(partial_dir),
        "--json",
    )
    assert partial.returncode == 0, partial.stdout + partial.stderr
    partial_summary = json.loads(partial.stdout)
    assert partial_summary["status"] == "partial"
    assert partial_summary["data"]["discovery_failed_count"] >= 1
    partial_manifest = json.loads((partial_dir / "manifest.json").read_text(encoding="utf-8"))
    assert partial_manifest["status"] == "partial"
    assert "opencode" in partial_manifest["failed_providers"]
    assert partial_manifest["discovery_failed_count"] == len(partial_manifest["failed_providers"])


def test_emit_bundle_empty_candidates_exit_zero_without_creating_dir(cli: CliFixture) -> None:
    only_session(cli)
    cli.write([header(), message("user", "outside range")])

    target = cli.root / "should-not-exist" / "bundle"
    text_run = cli.run(
        "--collect",
        "--since",
        "2026-02-01",
        "--until",
        "2026-02-01",
        "-q",
        "provider:codex",
        "--emit-bundle",
        "--output",
        str(target),
        "--lang",
        "en",
    )
    assert text_run.returncode == 0, text_run.stdout + text_run.stderr
    assert not text_run.stdout
    assert "No sessions found in range 2026-02-01 ~ 2026-02-01." in text_run.stderr
    assert not target.exists() and not target.parent.exists()

    json_run = cli.run(
        "--collect",
        "--since",
        "2026-02-01",
        "--until",
        "2026-02-01",
        "-q",
        "provider:codex",
        "--emit-bundle",
        "--output",
        str(target),
        "--json",
    )
    assert json_run.returncode == 0, json_run.stdout + json_run.stderr
    doc = json.loads(json_run.stdout)
    assert doc["schema_version"] == 1
    assert doc["kind"] == "collect_bundle"
    assert doc["status"] == "ok"
    assert doc["data"]["session_count"] == 0
    assert doc["data"]["unit_count"] == 0
    assert doc["data"]["bundle_dir"] is None
    assert not target.exists() and not target.parent.exists()


@pytest.mark.skipif(os.name == "nt", reason="Symlink creation requires privileges on Windows")
def test_emit_bundle_rejects_source_dir_regular_file_and_symlinks(cli: CliFixture) -> None:
    only_session(cli)
    cli.write([header(), message("user", "real work")])
    before = cli.fixtures.source_manifest(cli.root)

    in_source = cli.root / "sources" / "codex" / "bundle"
    source_fail = cli.run(*ARGS, "--emit-bundle", "--output", str(in_source), "--lang", "en")
    assert source_fail.returncode == 1
    assert not source_fail.stdout
    assert "Failed to write collect output" in source_fail.stderr
    assert not in_source.exists()

    # Case-insensitive source path check on macOS/Windows and --save inside source check
    save_in_source = cli.root / "sources" / "codex" / "report.md"
    save_fail = cli.run(
        *ARGS,
        "--emit-bundle",
        "--output",
        str(cli.root / "clean-bundle"),
        "--save",
        str(save_in_source),
        "--lang",
        "en",
    )
    assert save_fail.returncode == 1
    assert not save_fail.stdout
    assert "outside the Provider source directory" in save_fail.stderr
    assert not (cli.root / "clean-bundle").exists()

    regular_file = cli.root / "existing-file.txt"
    regular_file.write_text("keep", encoding="utf-8")
    file_fail = cli.run(*ARGS, "--emit-bundle", "--output", str(regular_file), "--lang", "en")
    assert file_fail.returncode == 1
    assert not file_fail.stdout
    assert "directory" in file_fail.stderr
    assert regular_file.read_text(encoding="utf-8") == "keep"

    real_dir = cli.root / "real-target"
    real_dir.mkdir(mode=0o700)
    symlink_dir = cli.root / "bundle-link"
    symlink_dir.symlink_to(real_dir)
    for bad_target in [
        str(symlink_dir),
        f"{symlink_dir}/",
        str(symlink_dir / "nested"),
        str(cli.root / "missing-dir" / ".." / "bundle-link"),
        str(symlink_dir / ".." / "escaped-bundle"),
        str(cli.root / "missing-dir" / ".." / "bundle-link" / ".." / "mixed-bundle"),
    ]:
        link_fail = cli.run(*ARGS, "--emit-bundle", "--output", bad_target, "--lang", "en")
        assert link_fail.returncode == 1
        assert not link_fail.stdout
        assert "symlink" in link_fail.stderr
    assert not any(real_dir.iterdir())
    assert not (cli.root / "escaped-bundle").exists()
    assert not (cli.root / "mixed-bundle").exists()

    # Path with .. traversing through a missing dir under source must not create directories inside source
    dotdot_out = cli.root / "sources" / "codex" / "phantom" / ".." / ".." / ".." / "folded-bundle"
    dotdot_ok = cli.run(*ARGS, "--emit-bundle", "--output", str(dotdot_out), "--json")
    assert dotdot_ok.returncode == 0, dotdot_ok.stdout + dotdot_ok.stderr
    assert not (cli.root / "sources" / "codex" / "phantom").exists()
    assert (cli.root / "folded-bundle" / "manifest.json").is_file()

    # Pre-existing 0755 directory is rejected
    permissive_dir = cli.root / "permissive-dir"
    permissive_dir.mkdir(mode=0o755)
    permissive_dir.chmod(0o755)
    perm_fail = cli.run(*ARGS, "--emit-bundle", "--output", str(permissive_dir), "--lang", "en")
    assert perm_fail.returncode == 1
    assert not perm_fail.stdout
    assert "0700" in perm_fail.stderr

    # Non-empty 0700 directory is rejected so stale units cannot linger
    nonempty_dir = cli.root / "nonempty-dir"
    nonempty_dir.mkdir(mode=0o700)
    nonempty_dir.chmod(0o700)
    (nonempty_dir / "stale.md").write_text("old", encoding="utf-8")
    nonempty_fail = cli.run(*ARGS, "--emit-bundle", "--output", str(nonempty_dir), "--lang", "en")
    assert nonempty_fail.returncode == 1
    assert not nonempty_fail.stdout
    assert "empty" in nonempty_fail.stderr
    assert cli.fixtures.source_manifest(cli.root) == before


def test_emit_bundle_marks_partial_on_corrupt_jsonl_record_and_omits_out_of_range_title(cli: CliFixture) -> None:
    only_session(cli)
    lines = [
        json.dumps(header()),
        json.dumps(message("user", "OUT_OF_RANGE_JAN14_SECRET", stamp="2026-01-14T10:00:00Z")),
        "{broken json line",
        json.dumps(message("user", "IN_RANGE_JAN15_WORK", stamp="2026-01-15T10:00:00Z")),
    ]
    cli.source.write_text("\n".join(lines) + "\n", encoding="utf-8")

    out_dir = cli.root / "bundle-partial"
    res = cli.run(
        "--collect",
        "--since",
        "2026-01-15",
        "--until",
        "2026-01-15",
        "-q",
        "provider:codex",
        "--emit-bundle",
        "--output",
        str(out_dir),
        "--json",
    )
    assert res.returncode == 0, res.stdout + res.stderr
    manifest = json.loads((out_dir / "manifest.json").read_text(encoding="utf-8"))
    assert manifest["status"] == "partial"
    assert manifest["date_read_failed_count"] == 1
    assert f"codex://{IDENTITY}" in manifest["date_read_failed_sessions"]
    assert len(manifest["units"]) == 1
    unit_text = (out_dir / manifest["units"][0]["file"]).read_text(encoding="utf-8")
    assert "IN_RANGE_JAN15_WORK" in unit_text
    assert "OUT_OF_RANGE_JAN14_SECRET" not in unit_text
