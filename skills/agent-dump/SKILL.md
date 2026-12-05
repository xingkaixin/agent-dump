---
name: agent-dump
description: Use agent-dump CLI read-only to find, read, export, or summarize local AI coding sessions and prepare Agent handoffs.
---

# Agent Dump

Use the `agent-dump` CLI read-only; never modify or bypass it to read Provider source directories directly.

- Run `agent-dump --help` or `agent-dump <subcommand> --help` for current flags, formats, and examples.
- Prefer `--json` for machine parsing (`schema_version: 1`; inspect `status`, `failed_providers`, and `failed_sessions`).
- For bounded transcript reading, run `agent-dump <URI> --read-prompt` or `--read --json` and pass `--cursor` alone to resume.
- Entrypoints: existing `agent-dump`, or `bunx @agent-dump/cli` / `npx @agent-dump/cli` (Node.js ≥ 22), or `uvx agent-dump`.
