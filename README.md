![logo](https://raw.githubusercontent.com/xingkaixin/agent-dump/refs/heads/main/assets/logo.png)

# Agent Dump

A local AI session tool for individual developers and AI Agents. Find, read, export, and reuse conversations from 21 supported coding tools without modifying their source data.

[Usage guides](https://agent-dump.xingkaixin.me/guides/): export Codex or Claude Code sessions, search past decisions, hand context to an agent, create work reports, and save conversations to Obsidian. · [中文说明](README_zh.md)

## Get started

[Install the CLI](#installation), then choose a workflow. You need session history already saved on this machine by a [supported tool](#supported-ai-tools). Custom directories and provider-specific reading rules are documented in [Provider Path Discovery & Reading Rules](docs/providers/README.md).

### For developers

```bash
# Browse active sessions in this project
agent-dump browse --here --days 7

# Find sessions that touched a file or hit a tool error
agent-dump list --here -q 'file:auth.rs has:error' --days 30
agent-dump search 'auth timeout' --here --days 30

# Export as Markdown with YAML frontmatter and readable filenames (Obsidian/PKM friendly)
agent-dump export codex://SESSION_ID --format markdown --frontmatter --readable-names --output ./sessions
```

Copy a real URI from `list` or `search` in place of `codex://SESSION_ID`. Commands default to sessions updated in the time window; pass `--time-field created` to filter by creation time. Run `agent-dump export` without a URI to select and batch-export sessions interactively.

### For AI Agents

```bash
# Inspect supported formats and local roots, then find candidates
agent-dump providers --json
agent-dump list --here --days 7 --json

# Inspect metadata, then read bounded pages (or emit on-demand read instructions)
agent-dump head codex://SESSION_ID --json
agent-dump read codex://SESSION_ID --order asc --limit 20 --json
agent-dump read-prompt codex://SESSION_ID

# Prepare a deterministic, pre-sliced collect input bundle (no API config needed)
agent-dump collect --days 7 --emit-bundle --output ./bundle --save ./reports/weekly.md --json

# Or connect directly over local stdio MCP (strictly read-only)
agent-dump mcp
```

Always check exit codes and `status` (`ok` vs `partial`); a partial result is not a complete reading. Follow `read` cursors until top-level `has_more=false` and `data.next_cursor=null`. `--emit-bundle` and `--emit-prompt` prepare inputs for an external Agent rather than writing the final report. See [MCP server](#local-stdio-mcp-server), [machine-readable output](#machine-readable-output), [cited context exports](#message-locations-and-context), and [SKILL.md](skills/agent-dump/SKILL.md).

## Supported AI Tools

Run `agent-dump providers --json` to check detected roots and supported formats on your machine. Full resolution order, platform paths, and low-level reading rules live in [docs/providers/README.md](docs/providers/README.md).

| Provider | URI scheme | Env override / Default root | Guide & details |
| --- | --- | --- | --- |
| **OpenCode** | `opencode://<id>` | `OPENCODE_DB` / `~/.local/share/opencode/opencode.db` | [Guide](https://agent-dump.xingkaixin.me/guides/export-opencode-sessions/) · [V2 rules](docs/providers/opencode-v2.md) |
| **ZCode** | `zcode://<id>` | macOS `~/.zcode/cli/db/db.sqlite`, Windows `%USERPROFILE%\.zcode\cli\db\db.sqlite` | [Rules](docs/providers/README.md#opencode-and-zcode) |
| **Claude Code** | `claude://<id>` | `CLAUDE_CONFIG_DIRS`, `CLAUDE_CONFIG_DIR` / `~/.claude`, `~/.claude*`, XDG `claude`, macOS Claude Desktop | [Guide](https://agent-dump.xingkaixin.me/guides/export-claude-code-conversations/) · [Rules](docs/providers/README.md#claude-code-qoder-and-qoder-cn) |
| **Qoder** | `qoder://<id>` | `QODER_CONFIG_DIR` / `~/.qoder` | [Rules](docs/providers/README.md#claude-code-qoder-and-qoder-cn) |
| **Qoder CN** | `qoder-cn://<id>` | `QODERCN_CONFIG_DIR` / `~/.qoder-cn` | [Rules](docs/providers/README.md#claude-code-qoder-and-qoder-cn) |
| **Codex** | `codex://<id>` (`codex://threads/<id>`) | `CODEX_HOME` / `~/.codex` | [Guide](https://agent-dump.xingkaixin.me/guides/export-codex-session/) |
| **Kimi** | `kimi://<id>` | `KIMI_SHARE_DIR` / `~/.kimi` | [Rules](docs/providers/README.md#path-discovery) |
| **Kimi-Code** | `kimi-code://<id>` (subagents `kimi-code://<id>.<agent_id>`) | `KIMI_CODE_HOME` / `~/.kimi-code` | [Rules](docs/providers/README.md#path-discovery) |
| **Cursor** | `cursor://<composer_id>` (legacy `<requestid>`) | `CURSOR_DATA_PATH` / Cursor `User/globalStorage/state.vscdb` | [Guide](https://agent-dump.xingkaixin.me/guides/export-cursor-chat-history/) |
| **Droid** | `droid://<id>` | `FACTORY_HOME_OVERRIDE/.factory` / `~/.factory` | [Rules](docs/providers/README.md#path-discovery) |
| **Grok** | `grok://<id>` | `GROK_HOME` / `~/.grok` | [Rules](docs/providers/grok.md) |
| **Pi** | `pi://<id>` | `PI_CODING_AGENT_SESSION_DIR` / `~/.pi/agent/sessions` | [Rules](docs/providers/README.md#pi-and-oh-my-pi) |
| **Pi Roam** | `pi-roam://<id>` | `PI_ROAM_DATA_DIR` / platform Pi `pis/<name>` (`server/store.sqlite` + `workers/<id>/store.sqlite`) | [Rules](docs/providers/pi-roam.md) |
| **oh-my-pi** | `omp://<id>` | `XDG_DATA_HOME/omp/sessions` / `~/.omp/agent/sessions` | [Rules](docs/providers/README.md#pi-and-oh-my-pi) |
| **Gemini CLI** | `gemini-cli://<id>` | `GEMINI_CLI_HOME/.gemini/tmp` / `~/.gemini/tmp` | [Guide](https://agent-dump.xingkaixin.me/guides/export-gemini-cli-sessions/) |
| **DSH** | `dsh://<id>` | `DSH_HOME` / `~/.dsh` | [Rules](docs/providers/README.md#dsh) |
| **Dim** | `dim://<id>` | `DIMCODE_HOME` / `~/.dimcode`, `~/.dimcode-alpha`, `~/.dimcode-nightly` (`rust/dimcode.sqlite`) | [Rules](docs/providers/dim.md) |
| **DeepChat** | `deepchat://<id>` | `DEEPCHAT_USER_DATA_DIR` / DeepChat `app_db/agent.db` (unencrypted) | [Rules](docs/providers/README.md#deepchat) |
| **Cherry Studio** | `cherry://topic-<id>`, `cherry://session-<id>` | `CHERRYSTUDIO_USER_DATA_DIR` / CherryStudio 2.x `Data/cherrystudio.sqlite` | [Guide](https://agent-dump.xingkaixin.me/guides/export-cherry-studio-conversations/) |
| **MiniMax Code** | `minimax://<id>` | `MINIMAX_DATA_DIR` / `~/.minimax` (`v2/sqlite/runtime-state.sqlite`) | [Rules](docs/providers/minimax.md) |
| **Antigravity CLI** | `antigravity-cli://<id>` | `AGY_CONVERSATIONS_DIR` / `~/.gemini/antigravity-cli/conversations` + T3 ACP | [Rules](docs/providers/antigravity-cli.md) |

PRs are welcome to support additional AI coding tools. Except for MiniMax Code, normalized transcripts strip `system-reminder` and slash-command wrapper tags (`command-*`, `local-command-*`), trim trailing whitespace, and omit messages left empty by that cleanup.

## Features

- **Find past work**: Full-text search across titles, messages, reasoning, and tool state; filter with `--here`, `provider:`, `role:`, `path:`, `file:`, `model:`, `has:error`, `has:subagent`, and `limit:`.
- **Read in context**: Browse in a terminal TUI (`browse`), print a Session URI, page bounded JSON with cursors (`read`), or expose 5 read-only tools over local stdio MCP (`mcp`).
- **Export for reuse**: Export sessions or cited message excerpts to JSON, Markdown, self-contained HTML (`--format html --open`), or raw formats, with optional YAML frontmatter (`--frontmatter`) and deterministic readable filenames (`--readable-names`).
- **Summarize work**: Run `collect` with built-in AI summarization, or hand off a deterministic pre-sliced input pack (`--emit-bundle`) or prompt (`--emit-prompt`) to an external Agent.
- **Automate reliably**: Stable `--json` envelopes (`schema_version: 1`) with explicit `ok`/`partial`/`error` status, unknown counts kept explicit, and strictly read-only source access.

## Installation

Install the native Rust CLI with `uv`:

```bash
uv tool install agent-dump
```

Prebuilt artifacts support macOS x64/arm64, Linux x64 (glibc ≥ 2.17), and Windows x64 without a Rust compiler. See [source builds and Python API migration](docs/cli-compatibility.md#source-builds-and-python-api-migration) for other platforms.

### Other command entry points

| Purpose | Command |
| --- | --- |
| Install with pip | `pip install agent-dump` |
| Run with uvx | `uvx agent-dump --help` |
| Run with npx | `npx @agent-dump/cli --help` |
| Run with bunx | `bunx @agent-dump/cli --help` |

`bunx`, `npx`, and npm/pnpm/Bun installs require Node.js 22+. The npm wrapper preserves registry, auth, proxy, and CA settings and verifies platform-package checksums.

Supported npm native targets:

<!-- native-targets:start -->
- `darwin-x64`
- `darwin-arm64`
- `linux-x64`
- `win32-x64`
<!-- native-targets:end -->

### Native installation: curl, Homebrew and Scoop

**macOS / Linux shell installer** (verifies SHA-256 and version, installs to `~/.local/bin` without sudo):

```bash
curl -sSfL https://github.com/xingkaixin/agent-dump/releases/latest/download/install.sh | sh

# Pin version or directory:
curl -sSfL https://github.com/xingkaixin/agent-dump/releases/latest/download/install.sh | AGENT_DUMP_VERSION=1.3.1 AGENT_DUMP_INSTALL_DIR="$HOME/.local/bin" sh
```

**Homebrew** (macOS x64/arm64 and Linux x64):

```bash
brew install xingkaixin/tap/agent-dump
brew upgrade agent-dump
```

**Scoop** (Windows x64):

```powershell
scoop bucket add xingkaixin https://github.com/xingkaixin/scoop-bucket
scoop install xingkaixin/agent-dump
scoop update agent-dump
```

Linux ARM64, musl/Alpine, and Windows ARM64 have no prebuilt native binaries.

### Install as an Agent skill

```bash
npx skills add xingkaixin/agent-dump
```

## Usage

Use `agent-dump --help` or `agent-dump <command> --help` for focused, localized help (`--lang en|zh`).

### Commands

Subcommands are the recommended CLI surface. Equivalent `--flag` forms and legacy single-dash aliases remain supported; see [CLI compatibility](docs/cli-compatibility.md). Passing a bare `<URI>` (`agent-dump codex://SESSION_ID`) prints the transcript directly to stdout.

| Command | Equivalent | Purpose |
| --- | --- | --- |
| `list [QUERY_URI]` | `--list` | List sessions without exporting |
| `search <TERMS> [QUERY_URI]` | `--search <TERMS>` | Full-text search across transcripts |
| `browse [QUERY_URI]` | `--browse` | Interactive terminal session reader |
| `export [URI]` | `<URI> --format json` / `--interactive` | Export a session URI (defaults to `json`) or open interactive batch export |
| `head <URI>` | `<URI> --head` | Inspect lightweight metadata without loading full body |
| `read <URI>` | `<URI> --read` | Read bounded, cursor-paginated pages from a session |
| `read-prompt <URI>` | `<URI> --read-prompt` | Emit on-demand reading instructions for an external Agent |
| `collect [QUERY_URI]` | `--collect` | Summarize by date range, emit input bundle, or emit prompt |
| `mcp` | `--mcp` | Run the strictly read-only local stdio MCP server |
| `stats` | `--stats` | Session, token, and recorded cost statistics (`--group-by provider\|model\|day\|week\|month\|session`) |
| `providers` | `--providers` | Show provider capability matrix and local search roots |
| `config <view\|edit>` | `--config <view\|edit>` | View or edit `config.toml` |
| `reindex` | `--reindex` | Rebuild the local SQLite FTS5 search index |
| `shortcut <NAME> [ARGS]` | `--shortcut <NAME> [ARGS]` | Run a configured shortcut preset |

### Everyday examples

```bash
# List and filter with --here and structured query facets
agent-dump list --here --days 14
agent-dump list -q 'provider:codex,claude file:migrations/ has:error' --days 30
agent-dump list -q 'model:gpt-5 has:subagent limit:20' --json
agent-dump list 'agents://.?q=refactor&providers=codex,claude&file=auth&has=error&limit=20'

# Full-text search and cited context
agent-dump search 'auth timeout' --here --days 30
agent-dump search 'database locked' --locate --json -q 'provider:codex'

# Print directly to terminal, or export to files
agent-dump codex://SESSION_ID
agent-dump export codex://SESSION_ID --format json,markdown --frontmatter --readable-names --output ./sessions
agent-dump export codex://SESSION_ID --format html --open --output ./sessions
agent-dump export codex://SESSION_ID --format json --summary --output ./sessions
agent-dump export --here --format markdown --frontmatter --readable-names --output ./sessions

# Stats, provider roots, index maintenance, and config
agent-dump stats --since 2026-03-01 --until 2026-03-31 --group-by model --json
agent-dump providers --json
agent-dump reindex
agent-dump config view
```

### Structured query filters & `--here`

`--query` (`-q`) matches whitespace-separated literal terms case-insensitively across titles and transcripts (same semantics as `search`). Adding any structured key enables structured parsing (quote values with spaces):

- `provider:<names>` — comma-separated provider names (applied before discovery so unselected providers are never scanned)
- `role:<names>` — restrict matching to normalized roles (e.g. `user`, `assistant`)
- `path:<dir>` (alias `cwd:`) — filter by working directory (`path:.` matches the current directory)
- `file:<substr>` — filter sessions referencing a file path substring (indexed in search index v6; multiple `file:` values require all to match)
- `model:<substr>` — filter by session or message model substring
- `has:error` / `has:subagent` — filter sessions with tool errors or subagent activity
- `limit:<n>` — cap final global results (positive 64-bit integer)

`--here` is shorthand for `path:.` on `list`, `search`, `browse`, `export` (interactive), `stats`, and `collect`. It conflicts with explicit `path:`/`cwd:` in `--query` and with `agents://` query URIs.

Equivalent `agents://` query URI parameters: `agents://<path>?q=<terms>&providers=<names>&roles=<names>&file=<substr>&model=<substr>&has=<flags>&limit=<n>` (cannot be combined with `-q/--query`).

### Friendly Markdown exports (`--frontmatter` & `--readable-names`)

Both flags are opt-in (default off, leaving existing exports unchanged) and work in `export` / URI mode (full sessions and `--message` excerpts), `--interactive`, and `browse`. `--frontmatter` requires `markdown` in `--format`, and `--readable-names` requires at least one file export format (both work alongside `print`, e.g. `--format print,markdown`). Both are rejected with a conflict diagnostic on non-export modes (`mcp`, `list`, `search`, `head`, `read`, `read-prompt`, `collect`, `stats`, `providers`, `reindex`, `config`, and `--message --json`) and on print-only or non-Markdown outputs where they do not apply.

- **`--frontmatter`**: prepends a safely YAML-quoted frontmatter block (`---\n...\n---\n\n`) to exported Markdown files with `uri` (canonical `scheme://<id>`), `provider`, `id`, `title` (if non-empty), `created_at` / `updated_at` (UTC ISO 8601), `project` / `working_directory` (when known), `model` (when known), and `message_count` (exact integer when known). For `--message` Markdown excerpts, it also includes `locator`, `range` (`"<start>-<end>"`), and `status` (`"ok"` | `"partial"`).
- **`--readable-names`**: writes deterministic, collision-resistant filenames `<YYYY-MM-DD>-<slug>~<hash16><suffix>` using local `created_at` date, an ASCII lowercase title slug (capped at 48 chars, fallback `"session"`), and a 16-char (64-bit) SHA-256 prefix of `session.id`. The `~` delimiter keeps readable filenames strictly disjoint from default session-ID exports, and all path safety guards (reserved names, no symlinks, outside Provider source directories) still apply. Because the stem reflects `created_at` and `title`, re-exporting after a session's title or fallback creation date changes writes the updated filename without deleting earlier exports.

```bash
agent-dump export codex://SESSION_ID --format markdown --frontmatter --readable-names --output ~/Obsidian/AI-Sessions
```

### Offline HTML export (`--format html` & `--open`)

`--format html` renders a session or `--message` excerpt into a standalone, zero-network HTML5 page with collapsible tool calls, reasoning traces, turn navigation, and light/dark themes. Pass `--open` alongside `html` in `--format` to open the exported page in your default browser (at most one tab on batch exports; headless environments emit a warning without failing the export).

### Local stdio MCP server

`agent-dump mcp` starts a strictly read-only local MCP server over stdio using line-delimited JSON-RPC 2.0 on stdin/stdout (diagnostics go to stderr only). It exposes 5 read-only tools:

- `list_sessions` — list sessions with `days`/`since`/`until`, `time_field`, `provider`, `path`, `query`, `limit` (pass structured facets such as `role:`, `file:`, `model:`, `has:` inside `query`, e.g. `{"query": "role:user has:error"}`)
- `search_sessions` — full-text search (`terms`, optional `days`/`since`/`until`, `time_field`, `provider`, `path`, `query`, `limit`, and `locate: true` for message locators)
- `head_session` — lightweight metadata for one session URI
- `read_session_page` — bounded cursor-paginated transcript reading (`limit`, `max_chars`, `order`, `role`, `match`, `since`, `until`, `details`, `cursor`)
- `get_message_context` — read surrounding messages around a locator (`before`, `after`)

Example MCP client configuration (Claude Desktop, Cursor, Codex, etc.):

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

`mcp` rejects unrelated CLI flags (`--json`, `--list`, `--output`, `--frontmatter`, `--readable-names`, session URIs, etc.).

### Collect & external Agent handoff

`collect` gathers visible user/assistant text by local date (explicit `--since`/`--until` first, then `--days`, otherwise today) and summarizes it with built-in AI or hands it off to an external Agent without API keys:

```bash
# Built-in AI summary or dry-run preview
agent-dump collect --since 2026-03-01 --until 2026-03-07 --save ./reports/weekly.md
agent-dump collect --collect-mode insight --dry-run
agent-dump shortcut ob 20260408

# Recommended external-agent handoff: deterministic pre-sliced input bundle (no API config)
agent-dump collect --since 2026-03-01 --until 2026-03-07 \
  --emit-bundle --output ./bundle-2026-03-01 --save ./reports/weekly.md --json

# Alternative single-file prompt handoff + static manifest verification
agent-dump collect --since 2026-03-01 --until 2026-03-07 \
  --emit-prompt --output ./prompt.txt --save ./reports/weekly.md
agent-dump collect --verify-manifest ./prompt.txt --json
```

**`--emit-bundle`** writes a deterministic, pre-sliced input directory (`INSTRUCTIONS.md`, `manifest.json`, and `units/` with `<uri>#msg-<N>` locators) so an external Agent can read units directly without pagination scripts or `text_spans` offset math:

- Requires `--output <DIR>` pointing to a new or empty private (`0700`) directory outside Provider source roots (rejects non-empty directories, `..` traversal, and symlinks).
- Supports `--json` (returns `manifest_path`, `instructions_path`, `session_count`, `unit_count`; `manifest_path` is `null` when 0 sessions match).
- Conflicts with `--dry-run`, `--emit-prompt`, and `--verify-manifest`.

**`--emit-prompt`** emits a self-contained task prompt with a candidate manifest and per-session `read` commands (stdout by default, or atomic file write with `--output`; verify with `collect --verify-manifest <FILE> --json` before reading).

#### Collect coverage

- Collect filters visible user/assistant text by **actual local date** (splitting multi-day sessions into daily units; excluding system/developer/tool messages, reasoning, plans, tool state, and undated/inferred-time text).
- Discovery failures and per-session read/summary failures are tracked separately; partial runs continue and embed an explicit incomplete-report notice listing omitted session URIs.
- Events are chunked at most 3,200 Unicode characters; chunk summaries merge in groups of up to 8; model requests are capped at 64,000 characters and truncated responses fail explicitly.
- `pm` mode merges sessions only within the same date and known working directory; `insight` mode keeps per-session attribution.

### Recently active sessions

`--days` and `--since`/`--until` default to `updated_at` in `list`, `search`, `browse`, and `export` (interactive), surfacing older sessions with recent activity. Explicit `--since`/`--until` overrides `--days` (`--since` alone ends today; `--until` alone starts on the 1st of that month). Pass `--time-field created` to filter and sort by creation time. `stats` always uses creation time; `collect` uses text-segment local dates.

### Machine-readable output

Add `--json` to `list`, `search`, `stats`, `providers`, `head`, `read`, `--message` context, `collect --emit-bundle`, or `collect --verify-manifest` to write one JSON object (`schema_version: 1`) to stdout while keeping diagnostics on stderr.

```bash
agent-dump list --json
agent-dump search 'timeout' --json -q 'provider:codex'
agent-dump stats --json
agent-dump head codex://SESSION_ID --json
agent-dump providers --json
agent-dump collect --verify-manifest ./prompt.txt --json
```

- Envelope fields: `schema_version: 1`, `kind`, `status` (`ok`/`partial`/`error`), `data`, plus `failed_providers`, `failed_sessions`, and `error` where applicable.
- Unknown directories, models, and message counts are `null`; timestamps use UTC ISO 8601.
- Empty matches return an empty array and exit `0`; missing sources without an explicit provider scope exit `1`.

### Message locations and context

```bash
agent-dump search 'database locked' --locate --json -q 'provider:codex'
agent-dump codex://SESSION_ID --message 'REVISION:POSITION' --before 2 --after 3
agent-dump codex://SESSION_ID --message 'REVISION:POSITION' --json
agent-dump export codex://SESSION_ID --message 'REVISION:POSITION' --before 2 --after 3 --format json,markdown --frontmatter --output ./excerpts
```

Pass `locations[].locator` unchanged to `--message`. Context defaults to 3 messages before and after (clamped at boundaries). Stale locators fail before creating files. Context file exports write `<stem>.messages-<start>-<end>.json` / `.md` / `.html` (preserving canonical URI, locator, range, and status) and support `json`, `markdown`, and `html`.

### On-demand reading and Agent read prompts

```bash
# Generate self-contained read instructions without touching sources
agent-dump read-prompt codex://SESSION_ID

# Paginated direct reading
agent-dump read codex://SESSION_ID --order asc --limit 20 --max-chars 12000 --json
agent-dump read codex://SESSION_ID --cursor '<data.next_cursor>' --json
agent-dump read claude://SESSION_ID --role user --match 'database migration' --details --json
agent-dump read codex://SESSION_ID --since 2026-01-14 --until 2026-01-16 --json
```

- `--limit` (`1..100`, default `20`), `--max-chars` (`1..100000`, default `12000`), `--order` (`desc` default, or `asc`), `--role`, `--match` (case-insensitive literal phrase), `--details` (include reasoning/plans/tool state), `--since`/`--until` (local-date visible text filter; incompatible with `--details` and `--cursor`).
- Resume with `--cursor` **alone** (do not re-pass selection or budget flags) until top-level `has_more=false` and `data.next_cursor=null`.
- Without `--details`, messages include `text_spans` (`date`, `start`, `end`) for exact date slicing.

### TUI session reader

```bash
agent-dump browse
agent-dump browse --here --days 30
agent-dump browse --search "database lock" --format markdown --frontmatter --readable-names --output ./exports
```

`browse` (and `export` / `--interactive` in a terminal) opens a two-pane Ratatui reader with a top filter strip (below 90 columns, `Tab` switches panes). Provider sources remain strictly read-only.

- `↑`/`↓` or `j`/`k`: move or scroll · `Enter`/`→` (in list): open transcript · `←`: back to list · `Tab`: switch panes · `PageUp`/`PageDown`/`Home`/`End`: scroll.
- `s`: search sessions in current scope · `/`: find literal phrase in current session · `c`: clear search words (keeps active filters) · `n`/`N`: next/previous matching message.
- `Enter` (in body): expand/collapse tool details for the focused block (collapsed tools render compact `✓`/`✗`/`·` status summaries) · `t`: toggle tool details for all blocks.
- `y`: copy session URI (OSC 52) · `Y`: copy focused message or previewed excerpt text (OSC 52) · `C`: copy cited Markdown excerpt with `source: <uri>#msg-<start>-<end>` header (OSC 52).
- `.`: toggle current directory (`--here`) filter (fixed when another explicit `path:`/`cwd:` is set) · `p`: cycle provider filter · `d`: cycle day window (`7` → `30` → `90` → `365`, including any custom initial `--days`; fixed when `--since`/`--until` is set) · `f`: toggle `has:error` filter · `r`: refresh discovery & clear cache.
- `x`: preview hit with ±3 surrounding messages (`+`/`-` adjusts radius; `x`/`Esc` exits preview).
- `Space`: mark sessions for batch export · `e`: export previewed excerpt, marked sessions, or current session (honors `--format`, `--output`, `--frontmatter`, `--readable-names`; default `json`, `print` unsupported).
- `?`: help & active scope · `q`/`Esc`/`Ctrl-C`: quit.

### Typical Errors & Exit Codes

Actionable diagnostics follow `--lang en|zh` and include a summary, searched roots or capability gaps, and next steps.

| Code | Meaning |
| --- | --- |
| `0` | Succeeded — including legitimately empty results (no sessions in window / no search hits) and partially successful interactive batch exports. |
| `1` | Failed — no local provider data, unreadable requested provider with no other matches, unresolved URI, all interactive exports failed, or invalid flag combination. |
| `2` | Argument parser usage error (unknown flag, invalid `--format` or `--days` value). |

### Configuration file

Default path: `~/.config/agent-dump/config.toml` (macOS/Linux) or `%APPDATA%/agent-dump/config.toml` (Windows). Written with `0600` permissions while preserving comments and field order.

```toml
[ai]
provider = "openai" # openai | anthropic
base_url = "https://api.openai.com/v1"
model = "gpt-4.1-mini"
api_key = "sk-..."
reasoning = "off" # off | default

[ai.extra_body]
# Vendor-specific parameters deep-merged into request bodies (e.g. reasoning_effort = "low")

[collect]
summary_concurrency = 4 # 1-32

[export]
output = "../exports" # relative paths resolve from the current working directory

[shortcut.ob]
params = ["date"]
args = [
  "--collect",
  "--save", "~/Notes/Inbox/{year}/{year_month}/agent-dump-collect-{date}.md",
  "--since", "{date}",
  "--until", "{date}",
]

[agent.claudecode]
deny = ["/path/to/private/project"] # collect-only directory exclusions
```

- `[ai].reasoning = "off"` (default) disables thinking (`enable_thinking: false` / `thinking: {type: "disabled"}`); `"default"` leaves server defaults untouched.
- `[agent.<name>].deny` applies only to `collect`; invalid TOML or malformed exclusion arrays stop `collect` before discovery.
- `[shortcut.<name>]` expands `args` using positional `params`; providing `date` also derives `{year}`, `{month}`, and `{year_month}`.

### Full Parameter Reference

| Parameter | Description | Default |
| --- | --- | --- |
| `uri` | Session URI (e.g. `codex://<id>`) or `agents://` query URI | - |
| `--list`, `--search`, `--browse`, `--interactive`/`-i`, `--head`, `--read`, `--read-prompt`, `--collect`, `--mcp`, `--stats`, `--providers`, `--config`, `--reindex`, `--shortcut` | Explicit mode flags (equivalent to the subcommands above) | help |
| `--days`, `-d` | Lookback positive integer days (when `--since`/`--until` omitted) | `7` (`collect`: today) |
| `--since`, `--until` | Inclusive local date range (`YYYY-MM-DD` or `YYYYMMDD`); overrides `--days` | - |
| `--time-field` | `updated` or `created` for `list`/`search`/`browse`/`interactive` | `updated` |
| `--query`, `-q` | Keyword and structured filter (`provider:`, `role:`, `path:`, `file:`, `model:`, `has:`, `limit:`) | - |
| `--here` | Filter to current working directory (`path:.`) | off |
| `--format` | Comma-separated: `json`, `markdown` (`md`), `html`, `raw`, `print` | URI `print`, `export <URI>` / interactive `json` |
| `--output` | Export base directory, `--emit-prompt` path, or `--emit-bundle` directory | config `export.output` or `./sessions` |
| `--open` | Open exported HTML page in default browser (requires `html` in `--format`) | off |
| `--frontmatter` | Prepend YAML metadata frontmatter to exported Markdown files | off |
| `--readable-names` | Use `<YYYY-MM-DD>-<slug>~<hash16>` export filenames | off |
| `--summary` | Add AI summary to URI JSON export (requires config and `json` format) | off |
| `--group-by` | Group `stats` rollups by `provider`, `model`, `day`, `week`, `month`, or `session` | `provider` |
| `--json` | Machine-readable JSON envelope on stdout | off |
| `--locate` | Include message locators in `search` results | off |
| `--message`, `--before`, `--after` | Read or export context around a locator (`before`/`after` default `3`) | - |
| `--limit`, `--max-chars`, `--order`, `--role`, `--match`, `--details`, `--cursor` | Bounded pagination options for `read` | `20` msgs / `12000` chars / `desc` |
| `--collect-mode`, `--save`, `--dry-run`, `--emit-prompt`, `--emit-bundle`, `--verify-manifest` | `collect` mode, output path, preview, external handoff, and manifest verification | `pm` |
| `--no-metadata-summary` | Hide metadata summary line in `list` and `interactive` | off |
| `--lang` | Force CLI locale (`en` or `zh`) | auto-detected |
| `--version` (`-v`), `-h`/`--help` | Show version or help and exit | - |

Compatibility aliases (`-days`, `-query`, `-format`, `-output`, `-summary`, `-config`, `-since`, `-until`, `-page-size`, `--capabilities`, `cwd:`, legacy `agent:keyword`) remain supported; see [docs/cli-compatibility.md](docs/cli-compatibility.md).

## Project Structure

```text
Cargo.toml              # Workspace, shared dependencies/lints and CLI release version
rustfmt.toml            # Stable Rustfmt, edition 2024, 80 columns
src/                    # CLI workflows, Collect, MCP server, and Ratatui terminal UI
crates/agent-dump-core/ # Providers, sessions, queries, FTS5 index, and export engine
resources/              # Embedded locales and prompts
tests/cli/              # Rust CLI contract tests
tests/tooling/          # Packaging and release configuration checks
scripts/                # Validated CLI benchmarks and paired release eval
packaging/              # Maturin builds and installation verification
npm/                    # Node launcher and platform packages
docs/                   # Provider rules, CLI compatibility, and maintainer guides
web/                    # Landing page
```

## Development

```bash
cargo build --locked --release
cargo test --locked --workspace
just isok        # Full local CI (Rustfmt, Clippy -D warnings, tests, Ruff, ty, npm, web)
just lint        # Rustfmt, Clippy, Ruff
just check       # Type checking
just test        # Workspace + CLI contract tests
```

Both crates enforce workspace lints from `Cargo.toml`: `unsafe_code = "deny"`, `clippy::all = "deny"`, `clippy::pedantic = "deny"`, and `clippy::nursery = "warn"` (gated with `-D warnings`).

## Release

Update the version in `Cargo.toml`, merge to `main`, and push a `vX.Y.Z` tag. [`release.yml`](./.github/workflows/release.yml) publishes PyPI wheels, GitHub Release native binaries, and `@agent-dump/cli` npm packages via OIDC/Trusted Publishing, followed by `distribution.yml` syncing Homebrew and Scoop.

## License

MIT
