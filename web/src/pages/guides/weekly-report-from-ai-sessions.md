---
layout: "../../layouts/Guide.astro"
locale: "en"
slug: "weekly-report-from-ai-sessions"
category: "reports"
order: 10
published: "2026-10-03"
updated: "2026-12-17"
title: "Weekly Work Reports from Codex & Claude Code Sessions"
description: "Turn local Codex and Claude Code sessions into a daily or weekly work report. Preview scope with --dry-run, emit a pre-sliced input bundle, or run AI collect."
faq:
  - question: "Do I need to configure an AI API key to build a weekly report?"
    answer: "No. Use collect --emit-bundle (recommended) or --emit-prompt to prepare deterministic inputs for an existing coding agent without configuring any API key in Agent Dump. An API key is only needed when you run built-in AI summarization."
  - question: "How does collect handle long sessions that span multiple days?"
    answer: "Collect filters visible user and assistant text by each segment's actual local date. Text from the requested week inside an older session is included, while text outside the period or without a reliable timestamp is excluded."
  - question: "What is the difference between pm mode and insight mode?"
    answer: "The default pm mode groups work by date and known working directory for status updates. --collect-mode insight keeps per-session attribution and focuses on goals, blockers, and turning points."
---

Agent Dump can collect saved coding conversations into a report of requested work, decisions, and reported results. Use it to prepare a daily note or weekly review, then verify the claims before sharing. A report summarizes dialogue; it does not independently verify that a change shipped.

```sh
npx @agent-dump/cli collect --days 7 --here --dry-run
```

Start with an [installed CLI](/#install) (or `npx`) and locally available session records.

## Preview the report scope

Choose explicit dates so the report can be reproduced. These are example dates; replace them with your reporting period:

```sh
agent-dump collect --since 2026-09-28 --until 2026-10-02 --query 'provider:codex,claude path:.' --dry-run
```

Run from the project directory. Dates include both endpoints and select visible text by its actual local date. Long sessions are split into daily units: this week’s text in an older session is included, while text outside the requested period is excluded. Text without a reliable timestamp is excluded; session dates are never substituted. Remove `path:.` if you want a report across projects.

Inspect the selected sources and any diagnostics before requesting summaries. A missing or unreadable source is a coverage gap, not proof that no work happened.

## Hand off to an existing agent (no API key required)

The recommended way to run summarization with an existing coding agent is `--emit-bundle`, which writes a deterministic, pre-sliced input directory (`INSTRUCTIONS.md`, `manifest.json`, and `units/` with `<uri>#msg-<N>` locators):

```sh
agent-dump collect --since 2026-09-28 --until 2026-10-02 --query 'provider:codex,claude path:.' --emit-bundle --output ./bundle --save ./reports/weekly.md --json
```

Point your agent at `./bundle/INSTRUCTIONS.md` and ask it to write `./reports/weekly.md`. Because the units are pre-sliced, the agent can read them directly without running pagination scripts.

If you prefer a single-file prompt instead of a bundle directory, emit a prompt and verify its manifest before reading:

```sh
agent-dump collect --emit-prompt --since 2026-09-28 --until 2026-10-02 --query 'provider:codex,claude path:.' --output ./prompt.txt --save ./reports/weekly.md
agent-dump collect --verify-manifest ./prompt.txt --json
```

`--save` names the eventual report path; neither `--emit-bundle` nor `--emit-prompt` writes the final report or calls a model.

## Generate with your configured AI provider

Configure the `[ai]` section using `agent-dump config edit`; see the [configuration reference](https://github.com/xingkaixin/agent-dump#configuration-file). Then run:

```sh
agent-dump collect --since 2026-09-28 --until 2026-10-02 --query 'provider:codex,claude path:.' --save ./reports/weekly.md
```

Unlike local search and export, built-in AI collect sends selected conversation content to the configured model provider. Choose an appropriate provider for your project and review the scope first.

Collect processes eligible user and assistant text in chunks. It excludes system/developer messages, tool results, reasoning, and plan data. Sessions without eligible visible text are skipped. The default PM report groups work by date and known working directory; `--collect-mode insight` instead lists what you set out to do, where you got stuck, and where your approach changed. Built-in report instructions currently produce Chinese reports.

## Check the result

Open `./reports/weekly.md` and review its date range, source attribution, omitted sessions, and incomplete sections. Full input coverage does not guarantee that every detail survived summarization. Check important conclusions against the original sessions using [search and message context](/guides/search-ai-coding-history/).

For a durable project notebook, see [saving conversations to Obsidian](/guides/save-ai-conversations-to-obsidian/).
