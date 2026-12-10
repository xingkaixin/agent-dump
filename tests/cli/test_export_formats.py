"""Export boundaries: byte preservation, partial success and source protection."""

import hashlib
import json
import re
import shutil
import subprocess

from cli_fixture import IDENTITY, header, message, write_jsonl
import pytest


def _parse_frontmatter(markdown: str) -> tuple[dict[str, object], str]:
    assert markdown.startswith("---\n"), markdown[:120]
    raw_meta, body = markdown[4:].split("\n---\n\n", 1)
    if ruby := shutil.which("ruby"):
        # Verify the emitted YAML frontmatter parses with a real YAML 1.2 parser (Psych/libyaml).
        proc = subprocess.run(  # noqa: S603
            [ruby, "-ryaml", "-rjson", "-e", "puts JSON.generate(YAML.safe_load(STDIN.read))"],
            input=f"---\n{raw_meta}\n---\n",
            text=True,
            capture_output=True,
            check=False,
        )
        assert proc.returncode == 0, proc.stderr
        parsed = json.loads(proc.stdout)
        assert isinstance(parsed, dict)
        return parsed, body
    parsed_fallback: dict[str, object] = {}
    for line in raw_meta.splitlines():
        key, raw_value = line.split(": ", 1)
        if raw_value.startswith('"'):
            parsed_fallback[key] = json.loads(raw_value)
        else:
            parsed_fallback[key] = int(raw_value)
    return parsed_fallback, body


@pytest.mark.parametrize("blocked", [(".json",), (".json", ".md", ".raw.jsonl")])
def test_file_export_failures_do_not_stop_other_formats(cli, blocked):
    before = cli.fixtures.source_manifest(cli.root)
    directory = cli.root / "exports" / "codex"
    directory.mkdir(parents=True)
    for suffix in blocked:
        (directory / f"{IDENTITY}{suffix}").mkdir()
    result = cli.run(f"codex://{IDENTITY}", "--format", "json,md,raw", "--output", "exports")
    assert result.returncode == (1 if len(blocked) == 3 else 0), result.stdout + result.stderr
    assert result.stdout.count("Diagnostic\n") == len(blocked)
    assert not result.stderr
    files = sorted(path.name for path in directory.iterdir() if path.is_file())
    assert files == sorted(f"{IDENTITY}{suffix}" for suffix in (".json", ".md", ".raw.jsonl") if suffix not in blocked)
    assert len(list(directory.iterdir())) == 3
    assert cli.fixtures.source_manifest(cli.root) == before


def test_codex_json_stats_sum_each_token_delta_once(cli):
    def usage(total, last):
        def counts(tokens):
            return {
                "input_tokens": tokens,
                "cached_input_tokens": tokens // 2,
                "output_tokens": tokens // 10,
                "total_tokens": tokens + tokens // 10,
            }

        return {
            "type": "event_msg",
            "payload": {
                "type": "token_count",
                "info": {"total_token_usage": counts(total), "last_token_usage": counts(last)},
            },
        }

    rate_limits_only = {"type": "event_msg", "payload": {"type": "token_count", "info": None}}
    cli.write([header(), message("user", "Keep"), usage(100, 100), usage(300, 200), usage(300, 200), rate_limits_only])
    result = cli.run(f"codex://{IDENTITY}", "--format", "json", "--output", "exports")
    assert result.returncode == 0, result.stderr
    stats = json.loads((cli.root / "exports" / "codex" / f"{IDENTITY}.json").read_text())["stats"]
    assert (stats["total_input_tokens"], stats["total_output_tokens"], stats["total_cache_read_tokens"]) == (
        300,
        30,
        150,
    )


def test_codex_reply_after_a_closed_plan_stays_a_message(cli):
    cli.write(
        [
            header(),
            message("user", "Plan it"),
            message("assistant", "<proposed_plan>\nStep one\n</proposed_plan>"),
            message("assistant", "Anything to adjust?"),
            message("user", "Use the other approach"),
        ]
    )
    result = cli.run(f"codex://{IDENTITY}", "--format", "json", "--output", "exports")
    assert result.returncode == 0, result.stderr
    messages = json.loads((cli.root / "exports" / "codex" / f"{IDENTITY}.json").read_text())["messages"]
    texts = [part.get("text") for item in messages for part in item["parts"] if part["type"] == "text"]
    assert texts == ["Plan it", "Anything to adjust?", "Use the other approach"]
    plan = next(part for item in messages for part in item["parts"] if part["type"] == "plan")
    assert (plan["approval_status"], plan["output"]) == ("fail", None)


def test_default_markdown_export_has_no_frontmatter_and_keeps_id_filename(cli):
    cli.write([header(), message("user", "Plain export"), message("assistant", "Reply")])
    result = cli.run("export", f"codex://{IDENTITY}", "--format", "markdown", "--output", "exports")
    assert result.returncode == 0, result.stdout + result.stderr
    exported = cli.root / "exports" / "codex" / f"{IDENTITY}.md"
    assert exported.is_file()
    content = exported.read_text(encoding="utf-8")
    assert content.startswith("# Session Dump\n")


def test_frontmatter_full_session_and_excerpt_markdown(cli):
    session_id = "019c213e-c251-73a3-af66-0000000000ff"
    tricky_title = 'Fix: "auth" --- injected: true \ufffe\\path'
    spaced_cwd = "/work/My  Project"
    records = [
        header(session_id, cwd=spaced_cwd),
        message("user", tricky_title),
        message("assistant", "Resolved needle-fm-ok"),
    ]
    rollout = cli.source.parent / f"rollout-2026-01-15T12-00-00-{session_id}.jsonl"
    write_jsonl(rollout, records)
    before = cli.fixtures.source_manifest(cli.root)

    # Alias URI (codex://threads/<id>) must still emit canonical codex://<id> in frontmatter.
    result = cli.run(
        "export",
        f"codex://threads/{session_id}",
        "--format",
        "json,markdown",
        "--frontmatter",
        "--output",
        "exports",
    )
    assert result.returncode == 0, result.stdout + result.stderr
    md_path = cli.root / "exports" / "codex" / f"{session_id}.md"
    json_path = cli.root / "exports" / "codex" / f"{session_id}.json"
    assert json.loads(json_path.read_text(encoding="utf-8"))["id"] == session_id

    raw_markdown = md_path.read_text(encoding="utf-8")
    assert "\ufffe" not in raw_markdown.split("\n---\n\n", 1)[0]
    meta, body = _parse_frontmatter(raw_markdown)
    assert body.startswith("# Session Dump\n")
    assert meta["uri"] == f"codex://{session_id}"
    assert meta["provider"] == "codex"
    assert meta["id"] == session_id
    assert meta["title"] == tricky_title
    assert str(meta["created_at"]).endswith("+00:00")
    assert str(meta["updated_at"]).endswith("+00:00")
    assert meta["working_directory"] == spaced_cwd
    assert meta["message_count"] == 2
    assert "locator" not in meta and "range" not in meta and "status" not in meta

    search = cli.run("search", "needle-fm-ok", "--locate", "--json", "-d", "36500", "-q", "provider:codex")
    assert search.returncode == 0, search.stderr
    item = next(row for row in json.loads(search.stdout)["data"] if row["id"] == session_id)
    locator = item["locations"][0]["locator"]

    excerpt = cli.run(
        f"codex://{session_id}",
        "--message",
        locator,
        "--before",
        "1",
        "--after",
        "0",
        "--format",
        "markdown",
        "--frontmatter",
        "--output",
        "excerpts",
    )
    assert excerpt.returncode == 0, excerpt.stdout + excerpt.stderr
    excerpt_path = cli.root / "excerpts" / "codex" / f"{session_id}.messages-1-2.md"
    ex_meta, ex_body = _parse_frontmatter(excerpt_path.read_text(encoding="utf-8"))
    assert ex_body.startswith("# Session Context\n")
    assert ex_meta["uri"] == f"codex://{session_id}"
    assert ex_meta["provider"] == "codex"
    assert ex_meta["id"] == session_id
    assert ex_meta["locator"] == locator
    assert ex_meta["range"] == "1-2"
    assert ex_meta["status"] == "ok"

    assert cli.fixtures.source_manifest(cli.root) == before

    # Recoverable corrupt line produces status: "partial" in excerpt frontmatter.
    write_jsonl(rollout, records, suffix=b"{corrupt jsonl\n")
    search_partial = cli.run("search", "needle-fm-ok", "--locate", "--json", "-d", "36500", "-q", "provider:codex")
    assert search_partial.returncode == 0, search_partial.stderr
    partial_item = next(row for row in json.loads(search_partial.stdout)["data"] if row["id"] == session_id)
    partial_locator = partial_item["locations"][0]["locator"]
    partial_excerpt = cli.run(
        f"codex://{session_id}",
        "--message",
        partial_locator,
        "--before",
        "0",
        "--after",
        "0",
        "--format",
        "markdown",
        "--frontmatter",
        "--output",
        "excerpts-partial",
    )
    assert partial_excerpt.returncode == 0, partial_excerpt.stdout + partial_excerpt.stderr
    partial_md = cli.root / "excerpts-partial" / "codex" / f"{session_id}.messages-2-2.md"
    partial_meta, _ = _parse_frontmatter(partial_md.read_text(encoding="utf-8"))
    assert partial_meta["range"] == "2-2"
    assert partial_meta["status"] == "partial"


def test_readable_names_deterministic_collision_free_and_interactive(cli):
    id_a = "019c213e-c251-73a3-af66-00000000000a"
    id_b = "019c213e-c251-73a3-af66-00000000000b"
    same_title = "Fix Auth: Timeout / Retry"
    sessions_dir = cli.source.parent
    write_jsonl(
        sessions_dir / f"rollout-2026-01-15T12-00-00-{id_a}.jsonl",
        [header(id_a), message("user", same_title), message("assistant", "reply-a")],
    )
    write_jsonl(
        sessions_dir / f"rollout-2026-01-15T12-00-00-{id_b}.jsonl",
        [header(id_b), message("user", same_title), message("assistant", "reply-b")],
    )
    before = cli.fixtures.source_manifest(cli.root)

    for sid in (id_a, id_b):
        for _ in range(2):
            res = cli.run(
                "export",
                f"codex://{sid}",
                "--format",
                "json,markdown",
                "--frontmatter",
                "--readable-names",
                "--output",
                "readable",
            )
            assert res.returncode == 0, res.stdout + res.stderr

    out_dir = cli.root / "readable" / "codex"
    md_files = sorted(path.name for path in out_dir.glob("*.md"))
    json_files = sorted(path.name for path in out_dir.glob("*.json"))
    assert len(md_files) == 2 and len(json_files) == 2

    short_a = hashlib.sha256(id_a.encode()).hexdigest()[:8]
    short_b = hashlib.sha256(id_b.encode()).hexdigest()[:8]
    assert short_a != short_b
    for name in md_files:
        assert re.match(r"^\d{4}-\d{2}-\d{2}-fix-auth-timeout-retry-[0-9a-f]{8}\.md$", name), name
    assert any(name.endswith(f"-{short_a}.md") for name in md_files)
    assert any(name.endswith(f"-{short_b}.md") for name in md_files)

    # Interactive batch export honors both --frontmatter and --readable-names.
    batch = cli.run(
        "export",
        "-d",
        "36500",
        "-q",
        "provider:codex reply-a",
        "--format",
        "markdown",
        "--frontmatter",
        "--readable-names",
        "--output",
        "batch",
        stdin="1\n",
    )
    assert batch.returncode == 0, batch.stdout + batch.stderr
    batch_files = list((cli.root / "batch" / "codex").glob("*.md"))
    assert len(batch_files) == 1
    assert batch_files[0].name.endswith(f"-{short_a}.md")
    batch_meta, _ = _parse_frontmatter(batch_files[0].read_text(encoding="utf-8"))
    assert batch_meta["uri"] == f"codex://{id_a}"

    # Excerpt export also honors --readable-names.
    search = cli.run("search", "reply-b", "--locate", "--json", "-d", "36500", "-q", "provider:codex")
    assert search.returncode == 0, search.stderr
    item_b = next(row for row in json.loads(search.stdout)["data"] if row["id"] == id_b)
    loc_b = item_b["locations"][0]["locator"]
    ex_res = cli.run(
        f"codex://{id_b}",
        "--message",
        loc_b,
        "--format",
        "markdown",
        "--frontmatter",
        "--readable-names",
        "--output",
        "readable-excerpts",
    )
    assert ex_res.returncode == 0, ex_res.stdout + ex_res.stderr
    ex_files = list((cli.root / "readable-excerpts" / "codex").glob("*.md"))
    assert len(ex_files) == 1
    assert re.match(
        rf"^\d{{4}}-\d{{2}}-\d{{2}}-fix-auth-timeout-retry-{short_b}\.messages-1-2\.md$",
        ex_files[0].name,
    ), ex_files[0].name
    assert cli.fixtures.source_manifest(cli.root) == before


def test_readable_names_disambiguates_real_short8_prefix_collisions(cli):
    # Two distinct IDs that share the exact same 8-hex SHA-256 prefix (`d8d1b584`).
    id_a = "sess-coll-24891"
    id_b = "sess-coll-62922"
    hash_a = hashlib.sha256(id_a.encode()).hexdigest()
    hash_b = hashlib.sha256(id_b.encode()).hexdigest()
    assert hash_a[:8] == hash_b[:8] == "d8d1b584"
    assert hash_a[:32] != hash_b[:32]

    same_title = "Same Collision Title"
    sessions_dir = cli.source.parent
    write_jsonl(
        sessions_dir / f"rollout-2026-01-15T12-00-00-{id_a}.jsonl",
        [header(id_a), message("user", same_title), message("assistant", "unique-coll-a")],
    )
    write_jsonl(
        sessions_dir / f"rollout-2026-01-15T12-00-00-{id_b}.jsonl",
        [header(id_b), message("user", same_title), message("assistant", "unique-coll-b")],
    )
    before = cli.fixtures.source_manifest(cli.root)

    # Sequential single-session exports must NOT overwrite the earlier file.
    for sid in (id_a, id_b, id_a, id_b):
        res = cli.run(
            "export",
            f"codex://{sid}",
            "--format",
            "json,markdown",
            "--frontmatter",
            "--readable-names",
            "--output",
            "seq-coll",
        )
        assert res.returncode == 0, res.stdout + res.stderr

    seq_dir = cli.root / "seq-coll" / "codex"
    seq_md = sorted(seq_dir.glob("*.md"))
    seq_json = sorted(seq_dir.glob("*.json"))
    assert len(seq_md) == 2 and len(seq_json) == 2
    assert any(path.name.endswith(f"-{hash_a[:8]}.md") for path in seq_md)
    assert any(path.name.endswith(f"-{hash_b[:32]}.md") for path in seq_md)
    seq_ids = {_parse_frontmatter(path.read_text(encoding="utf-8"))[0]["id"] for path in seq_md}
    assert seq_ids == {id_a, id_b}

    # Interactive batch export selecting both colliding sessions must export both cleanly.
    batch = cli.run(
        "export",
        "-d",
        "36500",
        "-q",
        "provider:codex Same Collision Title",
        "--format",
        "markdown",
        "--frontmatter",
        "--readable-names",
        "--output",
        "batch-coll",
        stdin="1,2\n",
    )
    assert batch.returncode == 0, batch.stdout + batch.stderr
    batch_md = sorted((cli.root / "batch-coll" / "codex").glob("*.md"))
    assert len(batch_md) == 2
    assert any(path.name.endswith(f"-{hash_a[:32]}.md") for path in batch_md)
    assert any(path.name.endswith(f"-{hash_b[:32]}.md") for path in batch_md)
    batch_ids = {_parse_frontmatter(path.read_text(encoding="utf-8"))[0]["id"] for path in batch_md}
    assert batch_ids == {id_a, id_b}

    # Re-exporting one session individually into the batch directory stays on its
    # existing long32 filename instead of creating an extra short8 duplicate.
    single_after_batch = cli.run(
        "export",
        f"codex://{id_a}",
        "--format",
        "markdown",
        "--frontmatter",
        "--readable-names",
        "--output",
        "batch-coll",
    )
    assert single_after_batch.returncode == 0, single_after_batch.stdout + single_after_batch.stderr
    batch_md_after = sorted((cli.root / "batch-coll" / "codex").glob("*.md"))
    assert len(batch_md_after) == 2
    assert not any(path.name.endswith(f"-{hash_a[:8]}.md") for path in batch_md_after)
    assert cli.fixtures.source_manifest(cli.root) == before

    # Raw export re-exports cleanly in place as the same Codex session appends messages,
    # while a colliding session disambiguates to long32 and also re-exports after growth.
    rollout_a = sessions_dir / f"rollout-2026-01-15T12-00-00-{id_a}.jsonl"
    rollout_b = sessions_dir / f"rollout-2026-01-15T12-00-00-{id_b}.jsonl"
    raw_dir = cli.root / "raw-coll" / "codex"
    for step in range(3):
        if step > 0:
            with rollout_a.open("a", encoding="utf-8") as fh:
                fh.write(json.dumps(message("user", f"appended-a-{step}")) + "\n")
        res = cli.run("export", f"codex://{id_a}", "--format", "raw", "--readable-names", "--output", "raw-coll")
        assert res.returncode == 0, res.stdout + res.stderr
        raw_files = sorted(raw_dir.glob("*.raw.jsonl"))
        assert len(raw_files) == 1
        assert raw_files[0].name.endswith(f"-{hash_a[:8]}.raw.jsonl")
    assert "appended-a-2" in (raw_dir / sorted(raw_dir.glob("*.raw.jsonl"))[0].name).read_text(encoding="utf-8")

    for step in range(2):
        if step > 0:
            with rollout_b.open("a", encoding="utf-8") as fh:
                fh.write(json.dumps(message("user", f"appended-b-{step}")) + "\n")
        res = cli.run("export", f"codex://{id_b}", "--format", "raw", "--readable-names", "--output", "raw-coll")
        assert res.returncode == 0, res.stdout + res.stderr
    raw_files = sorted(raw_dir.glob("*.raw.jsonl"))
    assert len(raw_files) == 2
    assert any(path.name.endswith(f"-{hash_a[:8]}.raw.jsonl") for path in raw_files)
    long_b_raw = next(path for path in raw_files if path.name.endswith(f"-{hash_b[:32]}.raw.jsonl"))
    assert "appended-b-1" in long_b_raw.read_text(encoding="utf-8")

    # Long (>500-char) IDs sharing short8 (`378b7d2f`) exported WITHOUT --frontmatter
    # must not silently overwrite each other even though `- URI:` is truncated by safe_line.
    long_id_a = f"ses_{'a' * 510}_43559"
    long_id_b = f"ses_{'a' * 510}_126408"
    assert hashlib.sha256(long_id_a.encode()).hexdigest()[:8] == hashlib.sha256(long_id_b.encode()).hexdigest()[:8]
    write_jsonl(
        sessions_dir / "rollout-2026-01-15T12-00-00-long-a.jsonl",
        [header(long_id_a), message("user", "Long ID Collision"), message("assistant", "long-body-a")],
    )
    write_jsonl(
        sessions_dir / "rollout-2026-01-15T12-00-00-long-b.jsonl",
        [header(long_id_b), message("user", "Long ID Collision"), message("assistant", "long-body-b")],
    )
    for sid in (long_id_a, long_id_b):
        res = cli.run(
            "export",
            f"codex://{sid}",
            "--format",
            "markdown",
            "--readable-names",
            "--output",
            "long-plain",
        )
        assert res.returncode == 0, res.stdout + res.stderr
    long_md = sorted((cli.root / "long-plain" / "codex").glob("*.md"))
    assert len(long_md) == 2
    contents = [path.read_text(encoding="utf-8") for path in long_md]
    assert any("long-body-a" in text for text in contents)
    assert any("long-body-b" in text for text in contents)

    # Lossless JSON export of a >500-char ID still uses short8 when uncontested.
    long_json_res = cli.run(
        "export",
        f"codex://{long_id_a}",
        "--format",
        "json",
        "--readable-names",
        "--output",
        "long-json",
    )
    assert long_json_res.returncode == 0, long_json_res.stdout + long_json_res.stderr
    long_json_files = sorted((cli.root / "long-json" / "codex").glob("*.json"))
    assert len(long_json_files) == 1
    assert long_json_files[0].name.endswith(f"-{hashlib.sha256(long_id_a.encode()).hexdigest()[:8]}.json")

    # Alias URI >500 chars (canonical <=500 chars) exported twice without --frontmatter
    # must stay idempotent without spawning a duplicate file.
    alias_id = f"ses_{'b' * 488}"
    assert len(f"codex://{alias_id}") <= 500
    assert len(f"codex://threads/{alias_id}") > 500
    write_jsonl(
        sessions_dir / "rollout-2026-01-15T12-00-00-alias-long.jsonl",
        [header(alias_id), message("user", "Alias Long URI"), message("assistant", "alias-body")],
    )
    for _ in range(2):
        alias_res = cli.run(
            "export",
            f"codex://threads/{alias_id}",
            "--format",
            "markdown",
            "--readable-names",
            "--output",
            "alias-plain",
        )
        assert alias_res.returncode == 0, alias_res.stdout + alias_res.stderr
    alias_md = sorted((cli.root / "alias-plain" / "codex").glob("*.md"))
    assert len(alias_md) == 1

    # Pre-existing foreign file whose name matches B's long32 stem (e.g. another
    # session exported by literal ID) must NEVER be overwritten by B.
    foreign_dir = cli.root / "foreign-long32" / "codex"
    foreign_dir.mkdir(parents=True)
    # Determine exact date prefix from seq-coll's existing long32 filename for id_b.
    long_b_stem = next(p.stem for p in seq_md if p.name.endswith(f"-{hash_b[:32]}.md"))
    foreign_file = foreign_dir / f"{long_b_stem}.md"
    foreign_file.write_text(
        f'---\nuri: "codex://{long_b_stem}"\nid: "{long_b_stem}"\n---\n\n# Session Dump\n\nforeign-sentinel\n',
        encoding="utf-8",
    )
    res_b_free = cli.run(
        "export",
        f"codex://{id_b}",
        "--format",
        "markdown",
        "--frontmatter",
        "--readable-names",
        "--output",
        "foreign-long32",
    )
    assert res_b_free.returncode == 0, res_b_free.stdout + res_b_free.stderr
    assert "foreign-sentinel" in foreign_file.read_text(encoding="utf-8")
    assert len(list(foreign_dir.glob("*.md"))) == 2


def test_print_and_markdown_combined_preserves_frontmatter_and_readable_names(cli):
    cli.write([header(), message("user", "Combined print md"), message("assistant", "Answer body")])
    res = cli.run(
        "export",
        f"codex://{IDENTITY}",
        "--format",
        "print,markdown",
        "--frontmatter",
        "--readable-names",
        "--output",
        "combined",
    )
    assert res.returncode == 0, res.stdout + res.stderr
    assert "# Session Dump\n" in res.stdout
    assert "Answer body" in res.stdout
    md_files = list((cli.root / "combined" / "codex").glob("*.md"))
    assert len(md_files) == 1
    meta, body = _parse_frontmatter(md_files[0].read_text(encoding="utf-8"))
    assert meta["uri"] == f"codex://{IDENTITY}"
    assert "Answer body" in body
