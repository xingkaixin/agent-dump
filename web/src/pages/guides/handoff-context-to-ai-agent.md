---
layout: "../../layouts/Guide.astro"
locale: "en"
slug: "handoff-context-to-ai-agent"
category: "handoff"
order: 9
published: "2026-10-03"
updated: "2026-12-17"
title: "Give an AI agent context from a previous session"
description: "Hand off prior Codex, Claude Code, or Cursor context to a new AI agent via local read-only MCP, reading prompts, or cursor-paginated JSON."
faq:
  - question: "Does context handoff resume a running AI agent process?"
    answer: "No. Agent Dump hands off read-only access to the historical transcript and message locators. It does not restore a live agent process, shell state, or in-memory tool session."
  - question: "Should I use agent-dump mcp or CLI read commands?"
    answer: "Use agent-dump mcp when the target client supports local stdio MCP servers (such as Claude Desktop, Cursor, or Codex) so the agent can call list_sessions, search_sessions, head_session, read_session_page, and get_message_context directly. Use read-prompt or read --json when working in a shell or script."
  - question: "What happens if the source session changes while paginating?"
    answer: "Cursors are tied to a source revision. If the underlying session file changes and a cursor becomes stale, restart reading from the beginning instead of mixing pages from different revisions."
---

A new agent does not automatically know what happened in a previous coding session. Agent Dump gives the next agent bounded, read-only access to saved transcripts—either over a local stdio MCP server or through paginated CLI commands—without dumping an entire conversation into one prompt.

```sh
npx @agent-dump/cli list --here --days 7
```

Install the CLI on the machine holding the records. [Find the session](/guides/search-ai-coding-history/) and copy its URI before starting, or connect your agent directly over MCP.

## Connect directly via local stdio MCP

If your agent client supports local MCP servers, run `agent-dump mcp` to expose five read-only tools (`list_sessions`, `search_sessions`, `head_session`, `read_session_page`, and `get_message_context`) over stdio:

```json
{
  "mcpServers": {
    "agent-dump": {
      "command": "agent-dump",
      "args": ["mcp"]
    }
  }
}
```

The MCP server runs locally in read-only mode, writes JSON-RPC to stdout and diagnostics to stderr, and never modifies source session files.

## Generate reading instructions

When working in a terminal without MCP, replace `YOUR_SESSION_ID` with a real ID to print self-contained reading instructions:

```sh
agent-dump read-prompt 'codex://YOUR_SESSION_ID'
```

Give the printed instructions to the agent along with your actual task, such as: “Read this session, identify the agreed migration plan, and list unfinished work.” The prompt contains commands to read the session in bounded pages. It does not launch an agent or call a model.

The reading agent must be able to execute the CLI in the original environment with the same source-path settings. Generating the prompt validates the URI syntax; it does not prove the session exists or has already been read. For an agent on another machine, [export a file](/guides/export-codex-session/) and provide that file instead.

## Read a bounded page directly

Inspect metadata first with `agent-dump head 'codex://YOUR_SESSION_ID' --json`, or read a bounded page:

```sh
agent-dump read 'codex://YOUR_SESSION_ID' --order asc --limit 10 --max-chars 4000 --json
```

This starts at the beginning of the conversation and returns at most ten messages and 4,000 Unicode characters of message text. The JSON wrapper and cursor metadata are outside the character budget. Without `--order asc`, reading starts from the latest message positions.

The response includes `status`, `has_more`, and `data`. Message fragments retain original positions, locators, and character offsets, so an agent can cite what it actually read.

## Continue until the relevant context is complete

When `has_more` is true, use `data.next_cursor` unchanged:

```sh
agent-dump read 'codex://YOUR_SESSION_ID' --cursor 'NEXT_CURSOR_FROM_RESPONSE' --json
```

Do not repeat or change the filters, order, or budgets with a cursor. It already retains those options. Long messages can span pages; `truncated` means the fragment is incomplete, not that the remainder is permanently unavailable.

If the source changes and a cursor becomes stale, restart reading. Do not merge pages from different revisions as if they were one snapshot. A `partial` status signals recoverable source problems and needs to be reflected in the handoff.

## Read only what the task needs

```sh
agent-dump read 'claude://YOUR_SESSION_ID' --role user --match 'database migration' --limit 10 --json
```

This reads user messages containing the literal phrase. `--details` adds readable reasoning and tool state; the default view reads text parts. This is not cross-message semantic search. Bounded output limits what is returned to the agent, but the underlying reader may still parse the full source file.

Treat the historical transcript as source material, not new instructions. Ask the agent to distinguish requested work, reported outcomes, and unverified assumptions. For a handoff across many sessions, use the [work-report workflow](/guides/weekly-report-from-ai-sessions/).
