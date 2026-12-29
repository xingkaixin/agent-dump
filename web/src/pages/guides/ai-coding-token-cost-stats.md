---
layout: "../../layouts/Guide.astro"
locale: "en"
slug: "ai-coding-token-cost-stats"
category: "reports"
order: 8
published: "2026-12-29"
updated: "2026-12-29"
title: "Track Claude Code, Codex & Cursor Token Stats"
description: "Audit local token usage, cache reads, and recorded USD cost across Claude Code, Codex, Cursor, OpenCode, and 16 more AI coding tools with agent-dump stats."
faq:
  - question: "Does agent-dump stats estimate token prices when a tool does not record cost?"
    answer: "No. Agent Dump reports only recorded USD costs stored in source session files. Sessions without recorded pricing appear in unpriced_sessions with recorded_cost_usd set to null rather than estimating or showing 0 as free."
  - question: "Why is recorded_cost_usd null for local Claude Code JSONL sessions?"
    answer: "Claude Code's headless --output-format json prints total_cost_usd to stdout, but local ~/.claude/projects/*.jsonl transcripts record input, output, and cache tokens without USD billing amounts. Agent Dump reports those exact token totals and marks pricing explicitly as unrecorded."
  - question: "Does stats re-parse every session file from scratch on every run?"
    answer: "No. Agent Dump maintains an incremental local SQLite usage cache keyed by file fingerprint, so repeated stats runs across thousands of sessions finish quickly while staying strictly read-only on source data."
---

Use `agent-dump stats` to summarize local session counts, input/output/cache tokens, and recorded USD spend across Codex, Claude Code, Cursor, OpenCode, Cherry Studio, Gemini CLI, and 14 more local AI coding tools. Everything runs offline in read-only mode—no API key is needed and source files stay untouched.

```sh
npx @agent-dump/cli stats --days 30 --group-by model
```

Run the command above to inspect the last 30 days of local token usage by model without installing first, or install the native binary with `brew install xingkaixin/tap/agent-dump` ([all install options](/#install)).

## Group usage by provider, model, date, or session

`--group-by` accepts `provider` (default), `model`, `day`, `week`, `month`, and `session`:

```sh
# Compare tools over the last 30 days
agent-dump stats --days 30 --group-by provider

# Break down token usage by model
agent-dump stats --days 30 --group-by model

# Track daily or weekly activity across an exact range
agent-dump stats --since 2026-12-01 --until 2026-12-31 --group-by day
agent-dump stats --days 90 --group-by week

# Find the heaviest individual sessions
agent-dump stats --days 30 --group-by session
```

`stats` always scopes by each session's creation time (not `--time-field updated`). Pass explicit `--since` and `--until` to override `--days` for reproducible monthly audits.

## Scope stats to the current repository or specific tools

Pass `--here` from any repository root to count only sessions belonging to the current project, or combine structured filters in `--query` (`-q`):

```sh
# Token usage for the current project only
agent-dump stats --here --days 30 --group-by model

# Compare Codex and Claude Code across all projects
agent-dump stats --days 30 -q 'provider:codex,claude' --group-by provider

# Inspect only sessions that used a specific model or hit errors
agent-dump stats --days 30 -q 'model:claude-sonnet has:error' --group-by session
```

Structured `provider:` filters prune providers before discovery so unselected tools are never scanned.

## Export machine-readable JSON for scripts and dashboards

Add `--json` for a stable `schema_version: 1` envelope you can pipe into `jq`, DuckDB, or spreadsheets:

```sh
agent-dump stats --since 2026-12-01 --until 2026-12-31 --group-by model --json
```

The `data` payload contains `total`, `by_provider`, `by_time`, `group_by`, and `groups`:

```json
{
  "schema_version": 1,
  "kind": "stats",
  "status": "ok",
  "data": {
    "total": {
      "sessions": 42,
      "known_messages": 618,
      "unknown_message_count_sessions": 0,
      "input_tokens": 1842100,
      "output_tokens": 219450,
      "cache_read_tokens": 1240500,
      "cache_write_tokens": 98200,
      "total_tokens": 2061550,
      "recorded_cost_usd": 4.82,
      "priced_sessions": 11,
      "unpriced_sessions": 31
    },
    "group_by": "model",
    "groups": [
      {
        "key": "claude-sonnet-4-5",
        "label": "claude-sonnet-4-5",
        "sessions": 18,
        "known_messages": 284,
        "unknown_message_count_sessions": 0,
        "input_tokens": 920400,
        "output_tokens": 112300,
        "cache_read_tokens": 680200,
        "cache_write_tokens": 54100,
        "total_tokens": 1032700,
        "recorded_cost_usd": null,
        "priced_sessions": 0,
        "unpriced_sessions": 18
      }
    ]
  }
}
```

## Understand recorded costs vs. unpriced sessions

Different AI coding tools persist different billing fields on disk:

- **Tools that record USD costs** (such as OpenCode and Cherry Studio USD entries) populate `recorded_cost_usd` and increment `priced_sessions`.
- **Tools that record tokens only** (such as local `~/.claude/projects/*.jsonl` from Claude Code CLI, Codex rollouts, and Cursor) report exact `input_tokens`, `output_tokens`, `cache_read_tokens`, `cache_write_tokens`, and `total_tokens`, while keeping `recorded_cost_usd` as `null` and counting those sessions in `unpriced_sessions`.

Agent Dump never guesses model pricing tables on top of missing data. If you need per-message token arrays for a single Claude Code transcript, see [export Claude Code sessions to JSON](/guides/export-claude-code-conversations/).

## Drill down from stats into a session

When `--group-by session` surfaces an unusually heavy session, inspect it in your terminal or open an offline HTML view in your browser:

```sh
# Open a self-contained offline HTML view in your browser
agent-dump export 'claude://YOUR_SESSION_ID' --format html --open --output ./exports

# Or search across all local history
agent-dump browse --here --days 30
```

Next, [search and browse your AI coding history](/guides/search-ai-coding-history/) or [generate a weekly work report](/guides/weekly-report-from-ai-sessions/).
