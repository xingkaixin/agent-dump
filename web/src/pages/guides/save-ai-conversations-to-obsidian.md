---
layout: "../../layouts/Guide.astro"
locale: "en"
slug: "save-ai-conversations-to-obsidian"
category: "export"
order: 11
published: "2026-10-03"
updated: "2026-12-29"
title: "Save AI conversations to an Obsidian vault"
description: "Export Codex, Claude Code, and OpenCode sessions as Obsidian Markdown notes with YAML frontmatter and readable filenames. Read-only CLI, no plugin required."
faq:
  - question: "Do I need an Obsidian plugin to save AI conversations?"
    answer: "No. Agent Dump writes standard Markdown files directly into any folder inside your Obsidian vault. Use --frontmatter to add YAML properties (uri, provider, title, created_at, project, model) and --readable-names for date-prefixed filenames."
  - question: "Where do exported files go inside my vault?"
    answer: "Files are grouped by provider under your chosen output directory, such as AI Sessions/codex/ and AI Sessions/claudecode/. Re-exporting the same session overwrites the matching file, so keep your own notes separate and link to the export."
  - question: "Does this work with Cursor chat history?"
    answer: "Cursor supports --format json, --format html, and --format print, not --format markdown. To save a Cursor conversation as a Markdown note in Obsidian, redirect bare URI output: agent-dump 'cursor://YOUR_COMPOSER_ID' > '/path/to/Vault/AI Sessions/cursor-note.md'."
---

Agent Dump exports supported AI coding sessions as plain Markdown files—optionally with YAML frontmatter and readable date-prefixed filenames—so you can open, link, and query them inside Obsidian without installing a plugin.

```sh
npx @agent-dump/cli list --days 30 --query 'provider:codex,claude'
```

This is a manual, read-only export workflow rather than live synchronization. Use it for a debugging write-up, an architectural decision, or a project handoff worth keeping.

## Find the conversation to keep

After [installing Agent Dump](/#install) (or running via `npx`), list recent sessions:

```sh
agent-dump list --days 30 --query 'provider:codex,claude'
```

Copy the URI from the matching entry. If you remember only the subject, [search the conversation text](/guides/search-ai-coding-history/) first. Run the CLI on the machine where the original session is stored.

## Export to a dedicated vault folder

Replace both the session ID and the example vault path. Add `--frontmatter` for Obsidian YAML properties and `--readable-names` for `<YYYY-MM-DD>-<slug>~<hash>.md` filenames:

```sh
agent-dump export 'codex://YOUR_SESSION_ID' --format markdown --frontmatter --readable-names --output '/path/to/Your Vault/AI Sessions'
```

Quote paths containing spaces. On Windows, use your actual path, such as `C:\Notes\My Vault\AI Sessions`. The output directory must be writable and separate from any AI tool's session-source directory.

`--frontmatter` prepends YAML metadata (`uri`, `provider`, `id`, `title`, `created_at`, `updated_at`, `project`, `model`, and `message_count` when known) that Obsidian Properties and Dataview can index directly.

Exports are grouped by source tool. For Codex, look under `AI Sessions/codex/`. For Claude Code, use a `claude://...` URI; its Markdown files go under `AI Sessions/claudecode/`. The CLI prints the exact saved path.

## Add your own project note

Open the exported file in Obsidian. Keep your own decisions and follow-up tasks in a separate note and link to the export. That separates the original conversation record from your interpretation and avoids relying on an export file as your editable project plan.

Re-exporting the same session with default filenames overwrites the existing file (with `--readable-names`, a changed title writes a new filename without deleting older snapshots). The export is not automatically updated when the source conversation continues.

## Keep only the relevant context

A full conversation can be long. Use [message locations and excerpt export](/guides/search-ai-coding-history/#export-a-cited-context-excerpt) when you only need the decision and nearby discussion. Excerpt exports also support `--frontmatter`, preserving the source URI, locator, and message range in YAML properties.

For a readable summary across several conversations, generate a [work report](/guides/weekly-report-from-ai-sessions/) and save that report into the vault. Unlike a direct Markdown export, a report is a model-generated summary.

## Understand the archive limits

Markdown export is a readable transcript, not a backup of the original agent database, attachments, execution environment, or running task. Format support varies by provider: Cursor supports `json`, `html`, and `print`, not `markdown`. Run `agent-dump providers` to inspect available formats.

Review exported content before enabling vault sync or sharing notes. The export itself is local, but your vault's sync configuration controls where the saved files go afterward.
