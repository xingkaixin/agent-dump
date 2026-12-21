"""Mode precedence, conflicts, aliases and ignored options."""

from cli_fixture import IDENTITY, CliFixture
import pytest

URI = f"codex://{IDENTITY}"


@pytest.mark.parametrize(
    ("args", "code", "stream", "first_line"),
    [
        (
            ["--collect", "--dry-run", "--list"],
            1,
            "stdout",
            "❌ --collect cannot be used with --list.",
        ),
        (
            ["--collect", "--dry-run", "--list", "--output", "prompt.txt"],
            1,
            "stdout",
            "❌ --collect cannot be used with --list.",
        ),
        (
            ["--collect", "--output", "prompt.txt"],
            1,
            "stdout",
            "❌ --output in --collect mode requires --emit-prompt or --emit-bundle (use --save for the collect report path).",
        ),
        (
            ["--collect", "--dry-run", "--output", "prompt.txt"],
            1,
            "stdout",
            "❌ --output in --collect mode requires --emit-prompt or --emit-bundle (use --save for the collect report path).",
        ),
        (
            ["--collect", "--emit-prompt", "--dry-run", "--output", "prompt.txt"],
            1,
            "stderr",
            "❌ --emit-prompt cannot be used with --dry-run.",
        ),
        (
            ["--collect", "--emit-prompt", "--output", "prompt.txt", "--json"],
            1,
            "stderr",
            "--json cannot be used with --collect --emit-prompt; supported modes are list, search, --stats, --providers, --head, --read, --message context, --collect --emit-bundle, and --collect --verify-manifest.",
        ),
        (
            ["--emit-bundle", "--output", "bundle"],
            1,
            "stderr",
            "❌ --emit-bundle requires --collect mode.",
        ),
        (
            ["--collect", "--emit-bundle"],
            1,
            "stderr",
            "❌ --emit-bundle requires --output <DIR>.",
        ),
        (
            ["--collect", "--emit-bundle", "--dry-run", "--output", "bundle"],
            1,
            "stderr",
            "❌ --emit-bundle cannot be used with --dry-run.",
        ),
        (
            ["--collect", "--emit-bundle", "--emit-prompt", "--output", "bundle"],
            1,
            "stderr",
            "❌ --emit-bundle cannot be used with --emit-prompt.",
        ),
        (
            [URI, "--read", "--output", "prompt.txt"],
            1,
            "stderr",
            "--read cannot be used with --output.",
        ),
        (
            [URI, "--read", "--emit-bundle"],
            1,
            "stderr",
            "--read cannot be used with --emit-bundle.",
        ),
        (["--emit-prompt"], 1, "stderr", "❌ --emit-prompt requires --collect mode."),
        ([URI, "--head", "--summary"], 1, "stdout", "❌ --head cannot be used with --summary."),
    ],
)
def test_mode_contract(cli, args, code, stream, first_line):
    before = cli.fixtures.source_manifest(cli.root)
    result = cli.run(*args, "--lang", "en")
    assert result.returncode == code, result.stdout + result.stderr
    assert getattr(result, stream).splitlines()[0] == first_line
    if code:
        assert not (result.stderr if stream == "stdout" else result.stdout)
    assert cli.fixtures.source_manifest(cli.root) == before


@pytest.mark.parametrize(
    ("args", "ignored"),
    [
        (["--interactive", "agents://."], None),
        (["--stats", "--interactive", "agents://."], "--interactive, agents:// query URI"),
    ],
)
def test_query_uri_is_reported_ignored_only_when_unused(cli, args, ignored):
    result = cli.run(*args, "--lang", "en", stdin="\n")
    warning = "⚠️  Ignored lower-priority mode options: "
    reported = [line.removeprefix(warning) for line in result.stdout.splitlines() if line.startswith(warning)]
    assert reported == ([ignored] if ignored else []), result.stdout + result.stderr


def test_collect_only_options_are_reported_ignored(cli):
    result = cli.run("--list", "--since", "2026-01-01", "--dry-run", "--save", "report.md", "--lang", "en")
    assert result.returncode == 0, result.stdout + result.stderr
    assert result.stdout.splitlines()[0] == "⚠️  --dry-run, --save only apply to --collect and will be ignored."
    assert not (cli.root / "report.md").exists()

    providers = cli.run("--providers", "--since", "2026-01-01", "--until", "2026-01-07", "--lang", "en")
    assert providers.returncode == 0, providers.stdout + providers.stderr
    assert providers.stdout.splitlines()[0] == "⚠️  --since, --until do not apply in this mode and will be ignored."


def test_interactive_rejects_an_invalid_format_as_usage_error(cli):
    result = cli.run("--interactive", "--format", "bogus", "--lang", "en", stdin="\n")
    assert result.returncode == 2, result.stdout + result.stderr
    assert "invalid format list: bogus" in result.stderr
    assert not result.stdout


@pytest.mark.parametrize("mode", ["--list", "--stats"])
def test_unreadable_requested_provider_is_not_an_empty_result(cli, mode):
    database = cli.root / "broken.sqlite"
    database.write_text("not sqlite")
    cli.environment["OPENCODE_DB"] = str(database)
    result = cli.run(mode, "-q", "provider:opencode", "-d", "36500", "--lang", "en")
    assert result.returncode == 1, result.stdout + result.stderr


@pytest.mark.parametrize(
    ("args", "stream", "prefix"),
    [
        (["--verify-manifest", "manifest.txt"], "stdout", "❌ --verify-manifest requires --collect mode."),
        (
            ["--verify-manifest", "manifest.txt", "--json"],
            "stderr",
            "--json requires list, search, statistics, --providers, --head, --read, --message context, --collect --emit-bundle, or --collect --verify-manifest mode.",
        ),
        (
            ["--collect", "--verify-manifest", "manifest.txt", "--emit-prompt"],
            "stderr",
            "❌ --verify-manifest cannot be used with",
        ),
        (
            ["--collect", "--verify-manifest", "manifest.txt", "--emit-bundle"],
            "stderr",
            "❌ --verify-manifest cannot be used with",
        ),
        (
            ["--collect", "--verify-manifest", "manifest.txt", "--dry-run"],
            "stdout",
            "❌ --verify-manifest cannot be used with",
        ),
        (
            ["--collect", "--verify-manifest", "manifest.txt", "--dry-run", "--json"],
            "stderr",
            "❌ --verify-manifest cannot be used with",
        ),
        (
            ["--collect", "--verify-manifest", "manifest.txt", "--since", "2026-01-15"],
            "stdout",
            "❌ --verify-manifest cannot be used with",
        ),
        (
            ["--collect", "--verify-manifest", "manifest.txt", "--days", "7"],
            "stdout",
            "❌ --verify-manifest cannot be used with",
        ),
        (
            ["--collect", "--verify-manifest", "manifest.txt", "--output", "prompt.txt"],
            "stdout",
            "❌ --verify-manifest cannot be used with",
        ),
        (
            ["--collect", "--verify-manifest", "manifest.txt", "-q", "provider:codex"],
            "stdout",
            "❌ --verify-manifest cannot be used with",
        ),
        (
            ["--collect", "--verify-manifest", "manifest.txt", "agents://."],
            "stdout",
            "❌ --verify-manifest cannot be used with",
        ),
        (
            ["--collect", "--verify-manifest", "manifest.txt", "--list"],
            "stdout",
            "❌ --collect cannot be used with --list.",
        ),
    ],
)
def test_verify_manifest_mode_conflicts(cli: CliFixture, args: list[str], stream: str, prefix: str) -> None:
    before = cli.fixtures.source_manifest(cli.root)
    result = cli.run(*args, "--lang", "en")
    assert result.returncode == 1, result.stdout + result.stderr
    assert getattr(result, stream).startswith(prefix)
    assert not (result.stderr if stream == "stdout" else result.stdout)
    assert cli.fixtures.source_manifest(cli.root) == before


def _option_flags(help_text: str, heading: str) -> list[str]:
    section = help_text.split(f"{heading}\n", 1)[1].split("\n\n", 1)[0]
    return [line.strip().split("  ", 1)[0] for line in section.splitlines() if line.strip()]


@pytest.mark.parametrize(
    ("subcommand", "expected_opt", "absent_opt"),
    [
        ("list", "--days", "--verify-manifest"),
        ("search", "--locate", "--verify-manifest"),
        ("browse", "--search", "--verify-manifest"),
        ("export", "--format", "--json"),
        ("head", "--json", "--format"),
        ("read", "--cursor", "--verify-manifest"),
        ("read-prompt", "--lang", "--json"),
        ("collect", "--emit-prompt", "--cursor"),
        ("stats", "--days", "--time-field"),
        ("providers", "--json", "--days"),
        ("config", "--lang", "--days"),
        ("reindex", "--days", "--json"),
        ("shortcut", "--lang", "--days"),
        ("mcp", "--lang", "--json"),
    ],
)
def test_subcommand_help_is_focused_and_localized(
    cli: CliFixture,
    subcommand: str,
    expected_opt: str,
    absent_opt: str,
) -> None:
    en = cli.run(subcommand, "--help", "--lang", "en")
    assert en.returncode == 0 and not en.stderr
    assert f"agent-dump {subcommand}" in en.stdout
    assert "Usage:" in en.stdout and "Options:" in en.stdout and "Examples:" in en.stdout
    en_flags = _option_flags(en.stdout, "Options:")
    assert any(expected_opt in flag for flag in en_flags), en_flags
    assert all(absent_opt not in flag for flag in en_flags), en_flags

    zh = cli.run(subcommand, "--lang", "zh", "-h")
    assert zh.returncode == 0 and not zh.stderr
    assert f"agent-dump {subcommand}" in zh.stdout
    assert "用法:" in zh.stdout and "选项:" in zh.stdout and "示例:" in zh.stdout
    zh_flags = _option_flags(zh.stdout, "选项:")
    assert any(expected_opt in flag for flag in zh_flags), zh_flags
    assert all(absent_opt not in flag for flag in zh_flags), zh_flags


@pytest.mark.parametrize(
    ("subcommand", "has_here"),
    [
        ("list", True),
        ("search", True),
        ("browse", True),
        ("export", True),
        ("collect", True),
        ("stats", True),
        ("head", False),
        ("read", False),
        ("read-prompt", False),
        ("providers", False),
        ("config", False),
        ("reindex", False),
        ("shortcut", False),
    ],
)
def test_here_help_presence_by_subcommand(cli: CliFixture, subcommand: str, has_here: bool) -> None:
    en = cli.run(subcommand, "--help", "--lang", "en")
    assert en.returncode == 0 and not en.stderr
    en_flags = _option_flags(en.stdout, "Options:")
    assert ("--here" in en_flags) is has_here, (subcommand, en_flags)

    zh = cli.run(subcommand, "--help", "--lang", "zh")
    assert zh.returncode == 0 and not zh.stderr
    zh_flags = _option_flags(zh.stdout, "选项:")
    assert ("--here" in zh_flags) is has_here, (subcommand, zh_flags)


def test_global_help_is_preserved(cli: CliFixture) -> None:
    result = cli.run("--help", "--lang", "en")
    assert result.returncode == 0 and not result.stderr
    assert "Commands (equivalent to the listed options" in result.stdout
    assert "--verify-manifest" in result.stdout
    assert "--cursor" in result.stdout
    assert "--frontmatter" in result.stdout
    assert "--readable-names" in result.stdout


@pytest.mark.parametrize(
    ("subcommand", "has_export_flags"),
    [
        ("export", True),
        ("browse", True),
        ("list", False),
        ("search", False),
        ("head", False),
        ("read", False),
        ("read-prompt", False),
        ("collect", False),
        ("stats", False),
        ("providers", False),
        ("config", False),
        ("reindex", False),
        ("shortcut", False),
        ("mcp", False),
    ],
)
def test_export_friendly_help_presence_by_subcommand(
    cli: CliFixture,
    subcommand: str,
    has_export_flags: bool,
) -> None:
    for lang, heading in (("en", "Options:"), ("zh", "选项:")):
        res = cli.run(subcommand, "--help", "--lang", lang)
        assert res.returncode == 0 and not res.stderr
        flags = _option_flags(res.stdout, heading)
        assert ("--frontmatter" in flags) is has_export_flags, (subcommand, lang, flags)
        assert ("--readable-names" in flags) is has_export_flags, (subcommand, lang, flags)


@pytest.mark.parametrize(
    ("args", "lang", "stream", "expected"),
    [
        (["--read"], "en", "stderr", "--read requires a single session URI."),
        ([URI, "--read-prompt", "--json"], "en", "stderr", "--read-prompt cannot be used with --json."),
        (
            [URI, "--read", "--cursor", "r1.00", "--limit", "5", "--details"],
            "en",
            "stderr",
            "--cursor cannot be used with --limit, --details; it retains the original selection and budgets.",
        ),
        (
            ["browse", "--locate"],
            "en",
            "stderr",
            "--locate cannot be used with --browse; it requires --search in search mode.",
        ),
        (
            ["agents://.", "--message", "abc:1"],
            "en",
            "stderr",
            "--message requires a single session URI and cannot be used with agents:// query URI.",
        ),
        (["--locate"], "en", "stderr", "--locate requires --search."),
        (
            [URI, "--message", "abc:1", "--head"],
            "en",
            "stderr",
            "--message cannot be used with --head.",
        ),
        (
            [URI, "--message", "abc:1", "--json", "--format", "json"],
            "en",
            "stderr",
            "--message with --json cannot be used with --format.",
        ),
        (
            [URI, "--message", "abc:1", "--output", "out"],
            "en",
            "stderr",
            "--output with --message requires --format (json or markdown).",
        ),
        (
            ["--stats", "--time-field", "created"],
            "en",
            "stderr",
            "--time-field cannot be used with --stats; it requires list, search, browse, or interactive mode.",
        ),
        (
            ["--collect", "--verify-manifest", "manifest.txt", "--since", "2026-01-15"],
            "en",
            "stdout",
            "❌ --verify-manifest cannot be used with --since.",
        ),
        (
            [URI, "--read", "--output", "prompt.txt"],
            "zh",
            "stderr",
            "--read 不能与 --output 同时使用。",
        ),
        (
            ["--frontmatter"],
            "en",
            "stderr",
            "--frontmatter can only be used with session export, --interactive, or --browse mode.",
        ),
        (
            ["--readable-names"],
            "zh",
            "stderr",
            "--readable-names 仅支持会话导出、--interactive 或 --browse 模式。",
        ),
        (
            ["--list", "--frontmatter"],
            "en",
            "stderr",
            "--frontmatter cannot be used with --list; supported modes are session export, --interactive, and --browse.",
        ),
        (
            ["--search", "auth", "--readable-names"],
            "en",
            "stderr",
            "--readable-names cannot be used with --search; supported modes are session export, --interactive, and --browse.",
        ),
        (
            ["--collect", "--frontmatter"],
            "en",
            "stderr",
            "--frontmatter cannot be used with --collect; supported modes are session export, --interactive, and --browse.",
        ),
        (
            [URI, "--head", "--frontmatter"],
            "en",
            "stderr",
            "--frontmatter cannot be used with --head; supported modes are session export, --interactive, and --browse.",
        ),
        (
            [URI, "--read", "--frontmatter"],
            "en",
            "stderr",
            "--read cannot be used with --frontmatter.",
        ),
        (
            [URI, "--read-prompt", "--readable-names"],
            "en",
            "stderr",
            "--read-prompt cannot be used with --readable-names.",
        ),
        (
            ["--providers", "--readable-names"],
            "en",
            "stderr",
            "--readable-names cannot be used with --providers; supported modes are session export, --interactive, and --browse.",
        ),
        (
            ["--stats", "--frontmatter"],
            "en",
            "stderr",
            "--frontmatter cannot be used with --stats; supported modes are session export, --interactive, and --browse.",
        ),
        (
            ["--reindex", "--readable-names"],
            "en",
            "stderr",
            "--readable-names cannot be used with --reindex; supported modes are session export, --interactive, and --browse.",
        ),
        (
            ["--config", "view", "--frontmatter"],
            "en",
            "stderr",
            "--frontmatter cannot be used with --config; supported modes are session export, --interactive, and --browse.",
        ),
        (
            [URI, "--message", "abc:1", "--json", "--frontmatter"],
            "en",
            "stderr",
            "--message with --json cannot be used with --frontmatter.",
        ),
        (
            [URI, "--message", "abc:1", "--json", "--readable-names"],
            "en",
            "stderr",
            "--message with --json cannot be used with --readable-names.",
        ),
        (
            ["--list", "--frontmatter", "--readable-names"],
            "zh",
            "stderr",
            "--frontmatter, --readable-names 不能与 --list 同时使用；仅支持会话导出、--interactive 或 --browse 模式。",
        ),
        (
            ["export", URI, "--format", "print", "--frontmatter", "--readable-names"],
            "en",
            "stderr",
            "--frontmatter, --readable-names cannot be used with print-only output; specify a file export format (for example: --format markdown).",
        ),
        (
            [URI, "--message", "abc:1", "--frontmatter"],
            "en",
            "stderr",
            "--frontmatter cannot be used with print-only output; specify a file export format (for example: --format markdown).",
        ),
        (
            [URI, "--message", "abc:1", "--format", "json", "--frontmatter"],
            "en",
            "stderr",
            "--frontmatter requires markdown in --format (for example: --format markdown or --format json,markdown).",
        ),
        (
            ["export", URI, "--frontmatter"],
            "en",
            "stderr",
            "--frontmatter requires markdown in --format (for example: --format markdown or --format json,markdown).",
        ),
        (
            ["export", URI, "--frontmatter"],
            "zh",
            "stderr",
            "--frontmatter 需要 --format 包含 markdown（例如：--format markdown 或 --format json,markdown）。",
        ),
        (
            ["browse", "--frontmatter"],
            "en",
            "stderr",
            "--frontmatter requires markdown in --format (for example: --format markdown or --format json,markdown).",
        ),
        (
            ["export", URI, "--open"],
            "en",
            "stderr",
            "--open requires html in --format (for example: --format html or --format json,html).",
        ),
        (
            ["export", URI, "--open"],
            "zh",
            "stderr",
            "--open 需要 --format 包含 html（例如：--format html 或 --format json,html）。",
        ),
        (
            ["export", URI, "--format", "json", "--open"],
            "en",
            "stderr",
            "--open requires html in --format (for example: --format html or --format json,html).",
        ),
        (
            ["--list", "--open"],
            "en",
            "stderr",
            "--open cannot be used with --list; supported modes are session export, --interactive, and --browse.",
        ),
        (
            ["export", URI, "--format", "print", "--open"],
            "en",
            "stderr",
            "--open cannot be used with print-only output; specify a file export format (for example: --format markdown).",
        ),
    ],
)
def test_specific_conflict_diagnostics(
    cli: CliFixture,
    args: list[str],
    lang: str,
    stream: str,
    expected: str,
) -> None:
    result = cli.run(*args, "--lang", lang)
    assert result.returncode == 1, result.stdout + result.stderr
    assert getattr(result, stream).splitlines()[0] == expected
    assert not (result.stderr if stream == "stdout" else result.stdout)
