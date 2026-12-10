---
name: agent-dump
description: Use agent-dump CLI read-only to find, read, export, or summarize local AI coding sessions and prepare Agent handoffs.
---

# Agent Dump

Use `agent-dump` read-only. Never modify, migrate, or bypass it to read Provider source directories directly.

- **Entrypoints**: existing `agent-dump`, `bunx @agent-dump/cli` / `npx @agent-dump/cli` (Node.js ≥ 22), or `uvx agent-dump`.
- **Machine output**: prefer `--json` (`schema_version: 1`). Always check the exit code, `status` (`ok` vs `partial`), `failed_providers`, and `failed_sessions`.
- **Discovery**: run `agent-dump --help` or `agent-dump <subcommand> --help` for full flags and localized notes.

## 1. Inspect Providers & Find Recent or Project Sessions

```bash
agent-dump providers --json
agent-dump list --days 7 --json
agent-dump list --days 14 -q "path:." --json
agent-dump list --since 2026-01-01 --until 2026-01-07 -q "provider:codex,claude" --json
```

- Use `-q "path:."` to scope to the current working directory; combine with `provider:<names>`, `role:<names>`, or `limit:<n>`.
- Treat `status == "partial"` as incomplete coverage and inspect stderr / `failed_providers`.

## 2. Search Past Decisions & Extract Cited Context

```bash
agent-dump search "auth token" --locate --days 30 --json
agent-dump <URI> --message <LOCATOR> --before 2 --after 2 --json
```

- Every whitespace-separated search term must match (case-insensitive) across title, visible text, reasoning, and tool state.
- Pass the exact `locator` (`<revision>:<position>`) from `--locate` into `--message`; if stale, re-run `search --locate`.

## 3. Bounded Reading of a Single Session

```bash
agent-dump head <URI> --json
agent-dump read <URI> --order asc --limit 20 --max-chars 12000 --json
agent-dump read <URI> --cursor <NEXT_CURSOR> --json
```

- Start with `head <URI> --json` for metadata without loading the transcript body.
- Resume by passing `--cursor <NEXT_CURSOR>` **alone** (omit `--order`, `--limit`, `--max-chars`, `--role`, `--match`, `--since`, `--until`, `--details`) until top-level `has_more == false` and `data.next_cursor == null`.
- Add `--details` only when tool/reasoning details are needed; use `--since`/`--until` on `read` for local-date text filtering (mutually exclusive with `--details`).

## 4. Prepare Periodic Reports Without API Keys

Prefer `--emit-bundle` to write a deterministic, pre-sliced input pack (no pagination scripts or `text_spans` slicing math):

```bash
agent-dump collect --since 2026-01-01 --until 2026-01-07 \
  --emit-bundle --output ./bundle-2026-01-01 --save ./report.md --json
```

- Pass a fresh directory (or an empty `0700` directory) to `--output`; reusing a non-empty directory is rejected so stale units cannot linger.

- Read `data.manifest_path` and `data.instructions_path` from the JSON response; if `data.manifest_path` is `null` (0 matching candidates), stop cleanly without reading any prior directory contents.
- Otherwise read `INSTRUCTIONS.md` and `manifest.json` from those returned paths, then read each pre-sliced file in `units[].file` directly (`<uri>#msg-<N>` locators preserved).
- Check `manifest.json` `status` and `*_failed_count` / `date_read_failed_sessions`; note coverage gaps in the report written to `report_path`.
- Use `--collect-mode insight` for per-session insights (default is `pm`).
- Legacy handoff alternative when a single prompt file is preferred:

```bash
agent-dump collect --since 2026-01-01 --until 2026-01-07 \
  --emit-prompt --output ./prompt.txt --save ./report.md
agent-dump collect --verify-manifest ./prompt.txt --json
```
