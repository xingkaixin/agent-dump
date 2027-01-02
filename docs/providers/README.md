# Provider Path Discovery & Reading Rules

[English README](../../README.md) · [中文说明](#中文)

`agent-dump` resolves most session roots in this order: official environment variable → tool default directory → local development fallback under `data/<agent>`. ZCode currently uses only its macOS/Windows default database path. Path environment variables are trimmed, blank values are ignored, and a leading `~` expands to the home directory.

Run `agent-dump providers --json` to inspect registered URI schemes, supported export formats, and whether local search roots exist on this machine.

> Notes:
> - On Windows, prefer configuring the tool's official environment variable when available.
> - The `data/<agent>` fallback is kept for local development and tests.
> - Except for MiniMax Code, normalized transcripts drop `system-reminder` and slash-command wrapper tags (`command-*`, `local-command-*`), trim trailing whitespace, and omit messages left empty by that cleanup.

## Path Discovery

- **Codex** (`codex://<session_id>`, `codex://threads/<session_id>`): `CODEX_HOME` → `~/.codex` → `data/codex`
- **Claude Code** (`claude://<session_id>`): `CLAUDE_CONFIG_DIRS` (OS path-list separated, takes precedence over `CLAUDE_CONFIG_DIR`) → `CLAUDE_CONFIG_DIR` (each accepts either a config directory or a `projects` directory directly) → default multi-root discovery (`~/.claude/projects`, sibling `~/.claude*/projects`, `${XDG_CONFIG_HOME}/claude/projects` when `XDG_CONFIG_HOME` is absolute or `~/.config/claude/projects` on non-Windows, and on macOS `~/Library/Application Support/Claude/local-agent-mode-sessions/**/local_*/.claude/projects`) → `data/claudecode` fallback when none of the resolved roots exist. Setting `CLAUDE_CONFIG_DIRS` or `CLAUDE_CONFIG_DIR` isolates discovery to the explicit root(s) and disables automatic default and Claude Desktop scanning.
- **Qoder** (`qoder://<session_id>`): `QODER_CONFIG_DIR` → `~/.qoder` → `data/qoder`
- **Qoder CN** (`qoder-cn://<session_id>`): `QODERCN_CONFIG_DIR` → `~/.qoder-cn` → `data/qoder-cn`
- **Kimi** (`kimi://<session_id>`): `KIMI_SHARE_DIR` → `~/.kimi` → `data/kimi`
- **Kimi-Code** (`kimi-code://<session_id>`, subagents `kimi-code://<session_id>.<agent_id>`): `KIMI_CODE_HOME` → `~/.kimi-code` → `data/kimi-code`. Each `agents/<agent_id>/wire.jsonl` under a `sessions/<hash>/<id>/` directory with a sibling `state.json` is discovered as a session (`agents/main/wire.jsonl` keeps `kimi-code://<session_id>`, and other agents use `kimi-code://<session_id>.<agent_id>`); sessions without messages are skipped. Injected reminders (`origin.kind == "injection"`) are mapped to the `system` role (kept in exports and search, excluded from session titles and `collect`). The working directory comes from `workDir` or `custom.cwd` in `state.json`, then `session_index.jsonl` in the data root.
- **OpenCode** (`opencode://<session_id>`): `OPENCODE_DB` selects one database (relative to `XDG_DATA_HOME/opencode` or `~/.local/share/opencode`). Otherwise use `opencode.db` there, then the legacy Windows `LOCALAPPDATA`/`APPDATA` location, then `data/opencode/opencode.db`.
- **Droid** (`droid://<session_id>`): `FACTORY_HOME_OVERRIDE/.factory` → `~/.factory` → `data/droid`. Sessions are `<id>.jsonl` files in `sessions/` or `projects/` (or one folder below either; when both contain the same ID, `sessions/` wins) whose first line is a `session_start` record or a `system` record with a non-empty `session_id`/`sessionId`; sessions without visible messages are skipped, and so are messages marked `llm_only`. The working directory comes from `lastCwd`, `cwd`, `workingDirectory`, or `working_directory` in the header. Standalone `tool_call`/`toolCall` and `tool_result`/`toolResult` records are merged into tool parts, with errors taken from explicit `isError`/`is_error` flags or non-zero `exitCode`/`exit_code`. Token usage and the model prefer the sibling `<id>.settings.json`; when `.settings.json` has no positive `tokenUsage` (or no `model`), usage and model fall back to `agent_turn_figures` (`figures.tokenUsage.byModel`, then `figures.tokenUsage`, excluding `childTokenUsage`). Custom model ids map through `customModels` in the data root `settings.json`.
- **ZCode** (`zcode://<session_id>`): macOS `~/.zcode/cli/db/db.sqlite`; Windows `%USERPROFILE%\.zcode\cli\db\db.sqlite`; no Linux default path.
- **Cursor** (`cursor://<composer_id>`, legacy `cursor://<requestid>`): `CURSOR_DATA_PATH/globalStorage/state.vscdb`; defaults to the `User` directory under macOS `~/Library/Application Support/Cursor`, Windows `%APPDATA%\Cursor`, or Linux `${XDG_CONFIG_HOME:-~/.config}/Cursor`. The working directory comes from the workspace folder in `workspaceStorage/*/workspace.json` that lists the composer.
- **Grok** (`grok://<session_id>`): `GROK_HOME` → `~/.grok` → `data/grok`. Every `summary.json` under `sessions/`, at any depth, is a session when its `info` has both `id` and `cwd`; messages come from the sibling `updates.jsonl`, and sessions without messages are skipped. Prompts discarded by a rewind are left out of the transcript. See [Grok reading rules](grok.md).
- **Pi** (`pi://<session_id>`): `PI_CODING_AGENT_SESSION_DIR` → absolute `sessionDir` in the agent directory's `settings.json` → `<agent directory>/sessions` → `data/pi`. The agent directory is `PI_CODING_AGENT_DIR`, then `PI_HOME/agent`, then `~/.pi/agent`.
- **Pi Roam** (`pi-roam://<session_id>`, subagents `pi-roam://<session_id>.<conversation_id>`): `PI_ROAM_DATA_DIR` → platform Pi `pis/<name>` (macOS `~/Library/Application Support/Pi/pis/<name>`, Linux `${XDG_DATA_HOME:-~/.local/share}/pi/pis/<name>`, Windows `%LOCALAPPDATA%\Pi\pis\<name>`) → `data/pi-roam`. Reads `server/store.sqlite` and `workers/<id>/store.sqlite` read-only without raw export. See [Pi Roam reading rules](pi-roam.md).
- **oh-my-pi** (`omp://<session_id>`): `XDG_DATA_HOME/omp/sessions` when `XDG_DATA_HOME/omp` exists (not on Windows) → `~/.omp/agent/sessions` → `data/omp`.
- **Gemini CLI** (`gemini-cli://<session_id>`): `GEMINI_CLI_HOME/.gemini/tmp` → `~/.gemini/tmp` → `data/gemini-cli`. `GEMINI_CLI_HOME` is the directory that contains `.gemini`, not the data directory itself.
- **DSH** (`dsh://<session_id>`): `DSH_HOME` → `~/.dsh` → `data/dsh`. Sessions are logs under `sessions/<project>/<session>/`; attachments are read from `attachments/v1` in the data root.
- **Dim** (`dim://<session_id>`): `DIMCODE_HOME` (`$DIMCODE_HOME/rust/dimcode.sqlite`, or a direct `dimcode.sqlite` file path) → multi-channel discovery across `~/.dimcode/rust/dimcode.sqlite`, `~/.dimcode-alpha/rust/dimcode.sqlite`, and `~/.dimcode-nightly/rust/dimcode.sqlite`. Setting `DIMCODE_HOME` isolates discovery to that store. Reads SQLite read-only without raw export. See [Dim reading rules](dim.md).
- **DeepChat** (`deepchat://<session_id>`): `DEEPCHAT_USER_DATA_DIR/app_db/agent.db`; defaults to macOS `~/Library/Application Support/DeepChat/app_db/agent.db`, Windows `%APPDATA%\DeepChat\app_db\agent.db`, or Linux `${XDG_CONFIG_HOME:-~/.config}/DeepChat/app_db/agent.db`.
- **Cherry Studio** (`cherry://topic-<id>`, `cherry://session-<id>`): `CHERRYSTUDIO_USER_DATA_DIR` or `CHERRY_STUDIO_USER_DATA_DIR`, then `Data/cherrystudio.sqlite`; otherwise the first existing database in the user data directories configured by `~/.cherrystudio/boot-config.json`, then the platform default: macOS `~/Library/Application Support/CherryStudio`, Windows `%APPDATA%\CherryStudio`, or Linux `${XDG_CONFIG_HOME:-~/.config}/CherryStudio` (each with `Data/cherrystudio.sqlite`). Use the override for portable/dev installations or to select among multiple installations.
- **MiniMax Code** (`minimax://<session_id>`): `MINIMAX_DATA_DIR` → `MAVIS_DATA_DIR` → `~/.minimax`, or `~/.minimax-code` when only that directory has a database; the database is `v2/sqlite/runtime-state.sqlite` under the selected root. Only one root is selected; a missing explicit path never falls back to another installation.
- **Antigravity CLI** (`antigravity-cli://<conversation_id>`): `AGY_CONVERSATIONS_DIR` → `~/.gemini/antigravity-cli/conversations` → `data/antigravity-cli/conversations`. Each `<conversation_id>.db` below it is a session; the optional `conversation_summaries.db` in its parent directory supplies the title, working directory, and update time. Without `AGY_CONVERSATIONS_DIR`, discovery also includes `<T3 home>/userdata/providers/antigravity/*/antigravity-acp/conversations`, where T3 home is `T3CODE_HOME` or `~/.t3`. Use the same `T3CODE_HOME` as T3's `--base-dir` when configured. Each store reads its own optional summary database. A nonempty `AGY_CONVERSATIONS_DIR` disables automatic T3 discovery and keeps the existing local development fallback. All stores use `antigravity-cli://` URIs. Antigravity IDE `.gemini/antigravity/conversations/*.pb` files are not read.

## Provider-Specific Reading Rules

### Codex

Codex scans `sessions` and `archived_sessions` and reads only `rollout-*.jsonl` and `rollout-*.jsonl.zst`; when both exist, the uncompressed file wins. Raw export of a compressed rollout writes the decompressed JSONL. Titles come from the title index, then the first line of the first user message in the first 20 records that is not injected context. Developer and system messages, and user messages that contain injected-context markers, are excluded. Token totals add each `token_count` delta once, include remote compaction and subagent usage, exclude history a fork replays from its parent, and record cache reads. Subagent rollouts are listed as separate sessions; when the parent never received a completion notification, the subagent's final reply is inserted into the parent. Only subagents the parent rollout references are merged: thread ids it mentions, or threads created during its `spawn_agent` or `spawn_agents_on_csv` calls. Subagents the parent never references, such as guardian approval reviews, are not merged. For uncompressed files over 256 KiB, listing reads only the head and tail, so the message count is unknown.

### Claude Code, Qoder, and Qoder CN

Claude Code lists `<project>/<session>.jsonl` files and the subagent transcripts under `<session>/subagents/`, including workflow agents in `subagents/workflows/<run>/agent-*.jsonl`, while excluding `journal.jsonl` files. Each subagent is a separate session identified by its agent ID, and the parent message that starts it records `subagent_id`. Sessions without a visible message are skipped. Titles use the latest custom title, then the AI title, the subagent name or description, the adjacent Claude Desktop/Cowork `local_<id>.json` sidecar title (when `sessionId` and `cliSessionId` match), `sessions-index.json`, and the first line of the first user prompt within the first 20 records. Message counts include visible records only. Token totals keep the last usage of each API request, count cache reads and writes as input (falling back to `cache_creation.ephemeral_5m_input_tokens` + `ephemeral_1h_input_tokens` when `cache_creation_input_tokens` is absent or null), and add `usage.iterations[]` entries with `type == "advisor_message"` to both session totals and their respective advisor model without double-counting regular `message` iterations.

Qoder and Qoder CN keep the single-root Claude Code project layout under `projects/` and follow the same transcript rules; assistant messages are labeled `qoder` or `qoder-cn`.

### Pi and oh-my-pi

Pi session files must start with a `session` header record (oh-my-pi allows leading `title` records before `session`). Pi reads only the active branch: it follows `parentId` back from the last entry that has an id, so abandoned branches are excluded from exports, search, and counts. Legacy files without entry ids are read in file order. Tool results are merged into their tool calls with status and `details`; bash executions get a status from the exit code and cancellation flag. Only custom messages with `display: true` are kept. Tokens are recorded per message, and input includes cache reads and writes. Usage costs marked `totalFromProvider: false` are local estimates and are excluded from recorded cost. Sessions without visible messages are not listed. Titles come from the `session_info` name, then a `title` record, the header `title`, and the first user message. For files over 256 KiB, listing reads only the head and tail, so the message count is unknown.

oh-my-pi follows the Pi rules; assistant messages are labeled `omp`. Subagent and advisor transcripts in the directory named after a session file are listed as separate sessions, identified by their header `id`, without a link to the parent session.

### Gemini CLI

Gemini CLI lists `tmp/<project>/chats/*.jsonl` and legacy `*.json` chats, plus subagent chats in `chats/<parent session id>/`. A legacy `.json` chat that was resumed as `.jsonl` is read only from the `.jsonl` file. Files without a `sessionId` and sessions without messages are skipped. JSONL records are replayed in order, including `$set`, `$patch`, and `$rewindTo` updates. The working directory comes from `tmp/<project>/.project_root`. Titles use the chat `summary`, then the first user prompt that does not start with `<session_context>` or `<hook_context>`. User text prefers `displayContent`. Thought summaries become reasoning, and tool calls take results from the call record or a later `functionResponse`. Input tokens include cached and tool-use prompt tokens; output totals include thinking tokens. Subagent chats are listed as separate sessions without a link to the parent.

### DSH

DSH reads one log per session directory: the newest `session.jsonl`, `session.v<N>.jsonl` or `.jsonl.zstd` file by format version, then uncompressed before `.zstd`, then modification time. A log counts only in the directories DSH derives from its own working directory and session ID. Logs with an invalid header or non-contiguous sequence numbers and sessions without messages are skipped. A record or zstd frame still being written at the end is ignored, and raw export of a compressed log writes the decompressed JSONL. A forked session excludes the events it inherited from its parent. A streamed step without a final message is rebuilt from its chunks. Tool results are merged into their tool calls with status and metadata. Images are read only when the attachment matches its recorded SHA-256 digest and size; a message whose images are all unavailable shows `Image attachment unavailable`. Titles come from the session title, then the subagent label, the first user message, an inherited title and the working directory name. Input tokens include cache reads and writes, and output tokens include reasoning. Billing cost is never estimated.

### Dim

Dim reads `agent_sessions` and `timeline_events` read-only across `~/.dimcode`, `~/.dimcode-alpha`, and `~/.dimcode-nightly` (or `$DIMCODE_HOME` alone when set), deduplicating duplicate session IDs by newest update time and tolerating optional columns across storage schema versions. Timeline rows decode both single `encoding: "event"` and batched streaming `encoding: "output"` records on the `main` branch (falling back to the first branch). Runtime-only `input/message` injections and trailing `<dim-*>` blocks plus T3 ACP wrappers are stripped; truncated wrapper auto-titles fall back to the cleaned first user prompt. Tool calls deduplicate across `step/tool-use`, `step/tool-call`, and `step/model-content`, preserving `structuredContent`, `effects`, and `backgroundTask` in tool metadata for rich offline HTML and TUI visualization; `providers` exposes only `displayName` and never credentials. `leader_session_id` and `agent` tool results link parent and child sessions. Input tokens include cache reads/writes, output splits `completionTokens - reasoningTokens` to avoid double-counting, and only positive USD costs are recorded. Raw export is unsupported. See [Dim reading rules](dim.md).

### DeepChat

DeepChat reads saved sessions in the current `agent.db`, including migrated history, ACP sessions, and subagent sessions; drafts, sessions without messages, and sessions whose parent chain forms a loop are excluded. The update time is the latest of the session, message, block, and usage records. It supports listing, query, search, stats, collect, and print / JSON / Markdown exports. Structured messages take precedence over the `content` fallback, and plain-text `content` becomes message text. Text, reasoning, plan, image, and tool records are normalized; other blocks with text become message text, and compaction markers do not enter collect. Referenced sessions, attachment paths, and links become message text, so search finds them; JSON also keeps the attachment and link records. Attachment files and offloaded tool output are not read. Token totals come from `deepchat_usage_stats`, falling back to message metadata, with cached tokens capped at the input count; billing cost is unavailable.

SQLCipher databases, direct reads of legacy `chat.db`, and raw export are unsupported. The reader does not run DeepChat migrations or Tape recovery. Set `DEEPCHAT_USER_DATA_DIR` to read a custom user data directory.

### Cherry Studio

Cherry Studio supports listing, query, search, stats, collect, and print / JSON / Markdown exports from its current 2.x database, including migrated history. Ordinary chats expose only the active root-to-leaf path; other branches and parallel model replies are excluded from exports, search, and counts. Structural roots, records that are neither user nor assistant messages, and messages with neither content nor usage are excluded; sessions left without messages are not listed. Agent sessions are read chronologically and use their workspace as the working directory; ordinary chats have no working directory. Deleted sessions and messages are excluded. File parts become images or `Attachment:` text, and compact summaries become message text. Missing token totals are summed from their details, reasoning tokens are recorded, and recorded USD costs count toward the cost. An unnamed session takes its title from the first user message, then `Cherry Studio`; the update time is the session's last activity.

Text, reasoning, tool calls/results, code, and translations are normalized. JSON retains file references and control events; compaction summaries and internal events do not enter collect or search. Token totals come from message stats. Per-currency costs are preserved in JSON without conversion or an aggregate billing total. The reader never opens attachment files, scans SDK logs, or runs application migrations. Direct reads of 1.x IndexedDB/Redux data and raw export are unsupported.

### MiniMax Code

MiniMax Code supports listing, query, search, stats, collect, and print / JSON / Markdown exports from the current CLI's migrated display messages. Sessions without message rows, hidden root sessions, and internal peek/channel/cron sessions are excluded; hidden child sessions and archived sessions are kept. Untitled sessions use the first non-automated user message, and the update time includes message and token-usage times. Messages follow database row order and preserve text, reasoning, tool state/results, and attachment references; attachments and message errors also become text. Compaction and review events keep their user/assistant role with a label such as `Context compacted`, so they enter search and collect; system events and permission responses do not. A tool fails when its result reports `isError` or `error`, and a task tool's single child session becomes `subagent_id`. The session model comes from session metadata and remains unknown when absent. Token usage comes from `local_runtime_token_usage`: session stats count every row, and a turn with one model attaches its model, tokens (including reasoning), and recorded USD cost to the turn's last assistant message. Billing cost is never estimated.

Set `MINIMAX_DATA_DIR` explicitly for custom profiles or other directories. The reader does not read model-context JSONL or attachment files, run migrations, or recover rewound messages. Raw export, direct legacy storage reads, and desktop data are unsupported. Pending migrations and corrupt sessions produce diagnostics instead of appearing empty. See [MiniMax Code design and acceptance scope](minimax.md).

### Antigravity CLI

Antigravity CLI supports listing, query, search, stats, collect, and print / JSON / Markdown exports. Databases are opened read-only, and only the Protobuf fields for user prompts (including item segments and context URIs), assistant text and reasoning, API error notices, automated notifications, title updates, tool calls, known tool results, explicit errors, step times, and token usage are decoded. Known result text for step types 132, 8, 21, and 38 is kept in `output`, and explicit errors from `error_details` or step payloads set `status` to `error` with `error`; other numeric tool statuses remain `unknown` and keep the native step type and status in metadata. Successful `swarm add` calls record the created `conversation_id` in message `subagent_id`; pure tool-dispatch or empty known steps are omitted without warnings, and other unrecognized steps are skipped. Automated notifications (step type 101) use the `system` role so collect excludes them while exports and search retain them. Databases without steps are not listed. Titles come from the latest title step, the summary title, a child session's `agent_name`, the first user prompt, then the first automated notification. Steps without a native time use a valid positive summary update time or the database modification time and are marked as inferred, so collect excludes them. Usage repeated across retries is counted once and attached to the next assistant message; usage after the last step becomes a usage-only assistant message. Input includes cache tokens and session output includes reasoning; cost is not estimated. Without a valid summary workspace, candidate workspaces come from trajectory metadata; when multiple local workspaces exist, the active directory is selected from `history.jsonl`, user context URIs and tool inputs, then the parent session, falling back to the first local URI. Primary usage without a model ID uses the step model API name or display name; retries without model identity remain unknown. Raw export is unsupported. A malformed step or unsupported table fails only that session. See [Antigravity CLI reading rules](antigravity-cli.md).

### OpenCode and ZCode

OpenCode supports legacy SQLite and 2.x `session_v2/session_message`. When both schemas coexist, V2 wins for the same session ID. Until `migration.v1-v2` is completed, legacy sessions that OpenCode has not copied yet stay listed; after that only V2 is read, so sessions deleted in V2 do not come back. Sessions without visible messages are not listed, and message counts include only visible messages. An empty title falls back to the first user text, then `Untitled Session`. V2 messages follow `seq` order. Image attachments become image parts; other attachments, `@agent`/`@skill` mentions, errors and system, compaction or switch records become labelled text. Only invalid message JSON or a non-array assistant `content` fails a V2 session; other malformed fields are left empty. Input tokens include cache reads and writes, output tokens include reasoning, and legacy parent sessions add their descendants' usage. ZCode uses the legacy reader, skips `subagent_child` sessions and keeps plan and image parts. Synthetic input, system/skill messages, compaction and shell records are excluded from collect. `OPENCODE_DB` selects a custom or channel database; a missing explicit path never falls back, and `:memory:` is unavailable. Referenced attachment files are never opened. Running and archived records remain readable; pending inbox items are excluded. Raw export remains normalized `.raw.json`, not an OpenCode import file. See [OpenCode V2 design and acceptance scope](opencode-v2.md).

---

## 中文

[返回中文 README](../../README_zh.md)

`agent-dump` 大多数 Provider 按以下顺序解析会话数据根目录：官方环境变量 → 工具默认目录 → 本地开发回退路径 `data/<agent>`。ZCode 当前只使用 macOS/Windows 默认数据库路径。路径类环境变量会去除首尾空白，空值视为未设置，开头的 `~` 展开为用户目录。

运行 `agent-dump providers --json` 可检查已注册的 URI scheme、支持的导出格式以及本机搜索路径是否存在。

> 注意：
> - Windows 上建议优先配置工具官方环境变量。
> - `data/<agent>` 回退路径保留用于本地开发和测试。
> - 除 MiniMax Code 外，标准化正文会去掉 `system-reminder` 和斜杠命令包装标签（`command-*`、`local-command-*`），裁掉行尾空白，并省略清理后为空的消息。

### 路径发现

- **Codex**（`codex://<session_id>`、`codex://threads/<session_id>`）：`CODEX_HOME` → `~/.codex` → `data/codex`
- **Claude Code**（`claude://<session_id>`）：`CLAUDE_CONFIG_DIRS`（按系统路径分隔符拆分，优先于 `CLAUDE_CONFIG_DIR`）→ `CLAUDE_CONFIG_DIR`（两者均支持配置目录或直接传入 `projects` 目录）→ 默认多根目录发现（`~/.claude/projects`、同级 `~/.claude*/projects`、`XDG_CONFIG_HOME` 为绝对路径时的 `${XDG_CONFIG_HOME}/claude/projects` 或非 Windows 下的 `~/.config/claude/projects`，以及 macOS 下的 `~/Library/Application Support/Claude/local-agent-mode-sessions/**/local_*/.claude/projects`）→ 上述根目录均不存在时回退到 `data/claudecode`。设置非空 `CLAUDE_CONFIG_DIRS` 或 `CLAUDE_CONFIG_DIR` 时仅扫描显式根目录，关闭默认目录和 Claude Desktop 自动发现。
- **Qoder**（`qoder://<session_id>`）：`QODER_CONFIG_DIR` → `~/.qoder` → `data/qoder`
- **Qoder CN**（`qoder-cn://<session_id>`）：`QODERCN_CONFIG_DIR` → `~/.qoder-cn` → `data/qoder-cn`
- **Kimi**（`kimi://<session_id>`）：`KIMI_SHARE_DIR` → `~/.kimi` → `data/kimi`
- **Kimi-Code**（`kimi-code://<session_id>`，子代理 `kimi-code://<session_id>.<agent_id>`）：`KIMI_CODE_HOME` → `~/.kimi-code` → `data/kimi-code`。`sessions/<hash>/<id>/` 目录下存在 `state.json` 时，其下的每个 `agents/<agent_id>/wire.jsonl` 都会作为一个会话发现（`agents/main/wire.jsonl` 保持 `kimi-code://<session_id>`，其余子代理使用 `kimi-code://<session_id>.<agent_id>`），没有消息的会话会跳过。注入提醒（`origin.kind == "injection"`）会映射为 `system` 角色（导出与搜索保留，不作为会话标题且不进入 `collect`）。工作目录依次取 `state.json` 的 `workDir`、`custom.cwd`，再查数据根目录的 `session_index.jsonl`。
- **OpenCode**（`opencode://<session_id>`）：`OPENCODE_DB` 指定唯一数据库（相对路径以 `XDG_DATA_HOME/opencode` 或 `~/.local/share/opencode` 为基准）；未指定时读取该目录的 `opencode.db`，再回退到旧 Windows `LOCALAPPDATA`/`APPDATA` 路径和 `data/opencode/opencode.db`。
- **Droid**（`droid://<session_id>`）：`FACTORY_HOME_OVERRIDE/.factory` → `~/.factory` → `data/droid`。会话是 `sessions/` 或 `projects/`（及其下一层目录；同 ID 同时存在时优先 `sessions/`）中首行为 `session_start` 记录，或含非空 `session_id`/`sessionId` 的 `system` 记录的 `<id>.jsonl` 文件；没有可见消息的会话会跳过，标记为 `llm_only` 的消息也会跳过。工作目录依次取会话头的 `lastCwd`、`cwd`、`workingDirectory` 或 `working_directory`。独立的 `tool_call`/`toolCall` 与 `tool_result`/`toolResult` 记录会合并为工具块，仅按显式 `isError`/`is_error` 标记或非零 `exitCode`/`exit_code` 判定错误。Token 用量和模型优先取同名 `<id>.settings.json`；缺少正数 `tokenUsage`（或缺少 `model`）时，回退读取 `agent_turn_figures`（优先 `figures.tokenUsage.byModel`，否则 `figures.tokenUsage`，不计 `childTokenUsage`）。自定义模型 ID 通过数据根目录 `settings.json` 的 `customModels` 映射。
- **ZCode**（`zcode://<session_id>`）：macOS `~/.zcode/cli/db/db.sqlite`；Windows `%USERPROFILE%\.zcode\cli\db\db.sqlite`；Linux 无默认路径。
- **Cursor**（`cursor://<composer_id>`，兼容旧 `cursor://<requestid>`）：`CURSOR_DATA_PATH/globalStorage/state.vscdb`；默认使用 macOS `~/Library/Application Support/Cursor`、Windows `%APPDATA%\Cursor`、Linux `${XDG_CONFIG_HOME:-~/.config}/Cursor` 下的 `User` 目录。工作目录取自 `workspaceStorage/*/workspace.json` 中登记了该 composer 的工作区文件夹。
- **Grok**（`grok://<session_id>`）：`GROK_HOME` → `~/.grok` → `data/grok`。`sessions/` 下任意深度的 `summary.json`，只要 `info` 同时含 `id` 和 `cwd`，即为一个会话；消息来自同目录的 `updates.jsonl`，没有消息的会话会跳过。被 rewind 撤销的提问不进入正文。读取规则见 [Grok Provider](grok.md)。
- **Pi**（`pi://<session_id>`）：`PI_CODING_AGENT_SESSION_DIR` → agent 目录 `settings.json` 中的绝对路径 `sessionDir` → `<agent 目录>/sessions` → `data/pi`。agent 目录依次为 `PI_CODING_AGENT_DIR`、`PI_HOME/agent`、`~/.pi/agent`。
- **Pi Roam**（`pi-roam://<session_id>`，子代理 `pi-roam://<session_id>.<conversation_id>`）：`PI_ROAM_DATA_DIR` → 平台 Pi `pis/<name>`（macOS `~/Library/Application Support/Pi/pis/<name>`、Linux `${XDG_DATA_HOME:-~/.local/share}/pi/pis/<name>`、Windows `%LOCALAPPDATA%\Pi\pis\<name>`）→ `data/pi-roam`。以只读方式读取 `server/store.sqlite` 和 `workers/<id>/store.sqlite`，不支持 raw 导出。读取规则见 [Pi Roam Provider](pi-roam.md)。
- **oh-my-pi**（`omp://<session_id>`）：`XDG_DATA_HOME/omp` 存在时（Windows 除外）使用 `XDG_DATA_HOME/omp/sessions` → `~/.omp/agent/sessions` → `data/omp`。
- **Gemini CLI**（`gemini-cli://<session_id>`）：`GEMINI_CLI_HOME/.gemini/tmp` → `~/.gemini/tmp` → `data/gemini-cli`。`GEMINI_CLI_HOME` 指向包含 `.gemini` 的目录，而不是数据目录本身。
- **DSH**（`dsh://<session_id>`）：`DSH_HOME` → `~/.dsh` → `data/dsh`。会话是 `sessions/<project>/<session>/` 下的日志；附件从数据根目录的 `attachments/v1` 读取。
- **Dim**（`dim://<session_id>`）：`DIMCODE_HOME`（`$DIMCODE_HOME/rust/dimcode.sqlite` 或直接指向 `dimcode.sqlite`）→ 多渠道自动发现 `~/.dimcode/rust/dimcode.sqlite`、`~/.dimcode-alpha/rust/dimcode.sqlite` 与 `~/.dimcode-nightly/rust/dimcode.sqlite`。设置非空 `DIMCODE_HOME` 时仅读取该库。以只读方式读取 SQLite，不支持 raw 导出。读取规则见 [Dim Provider](dim.md)。
- **DeepChat**（`deepchat://<session_id>`）：`DEEPCHAT_USER_DATA_DIR/app_db/agent.db`；默认 macOS `~/Library/Application Support/DeepChat/app_db/agent.db`、Windows `%APPDATA%\DeepChat\app_db\agent.db`、Linux `${XDG_CONFIG_HOME:-~/.config}/DeepChat/app_db/agent.db`。
- **Cherry Studio**（`cherry://topic-<id>`、`cherry://session-<id>`）：`CHERRYSTUDIO_USER_DATA_DIR` 或 `CHERRY_STUDIO_USER_DATA_DIR` 下的 `Data/cherrystudio.sqlite`；未指定时，依次检查 `~/.cherrystudio/boot-config.json` 中配置的用户数据目录，再检查平台默认目录，使用第一个存在的数据库。默认目录为 macOS `~/Library/Application Support/CherryStudio`、Windows `%APPDATA%\CherryStudio`、Linux `${XDG_CONFIG_HOME:-~/.config}/CherryStudio`，数据库均位于其下的 `Data/cherrystudio.sqlite`。覆盖变量可用于便携版、开发版或选择多个安装中的一个。
- **MiniMax Code**（`minimax://<session_id>`）：`MINIMAX_DATA_DIR` → `MAVIS_DATA_DIR` → `~/.minimax`，只有 `~/.minimax-code` 存在数据库时改用该目录；数据库位于所选目录的 `v2/sqlite/runtime-state.sqlite`。只选择一个目录，显式路径不存在时不回退。
- **Antigravity CLI**（`antigravity-cli://<conversation_id>`）：`AGY_CONVERSATIONS_DIR` → `~/.gemini/antigravity-cli/conversations` → `data/antigravity-cli/conversations`。其下每个 `<conversation_id>.db` 是一个会话；父目录中可选的 `conversation_summaries.db` 提供标题、工作目录和更新时间。未设置 `AGY_CONVERSATIONS_DIR` 时，同时发现 `<T3 home>/userdata/providers/antigravity/*/antigravity-acp/conversations`，T3 home 按 `T3CODE_HOME`、`~/.t3` 选择。T3 使用 `--base-dir` 时，将 `T3CODE_HOME` 设为同一目录。各来源独立读取可选摘要库。非空 `AGY_CONVERSATIONS_DIR` 关闭 T3 自动发现，保留原有本地开发回退。所有来源沿用 `antigravity-cli://` URI。不读取 Antigravity IDE 的 `.gemini/antigravity/conversations/*.pb`。

### 各 Provider 读取规则

#### Codex

Codex 扫描 `sessions` 和 `archived_sessions`，只读取 `rollout-*.jsonl` 与 `rollout-*.jsonl.zst`；两者同时存在时使用未压缩文件。压缩会话的 raw 导出写出解压后的 JSONL。标题依次取标题索引、前 20 条记录中首条非注入上下文用户消息的第一行。developer/system 消息以及包含注入上下文标记的用户消息不进入导出。Token 按每次 `token_count` 增量累加一次，计入远程压缩和子 Agent 用量，不计 fork 从父会话回放的历史，并记录缓存读取。子 Agent 会话单独列出；父会话没有收到完成通知时，把子 Agent 的最终回复插入父会话。只合并父会话引用的子 Agent：父会话中出现的 thread id，或在其 `spawn_agent`、`spawn_agents_on_csv` 调用期间创建的线程；父会话没有引用的子 Agent（如 guardian 审批）不合并。超过 256 KiB 的未压缩文件在列表阶段只读取首尾，消息数为未知。

#### Claude Code、Qoder 与 Qoder CN

Claude Code 列出 `<项目>/<会话>.jsonl`，以及 `<会话>/subagents/` 下的子代理记录（含 `subagents/workflows/<run>/agent-*.jsonl` 中的 workflow agent），排除 `journal.jsonl`。每个子代理作为独立会话列出，以 agent ID 标识；父会话中启动它的消息记录 `subagent_id`。没有可见消息的会话不列出。标题依次取最新的自定义标题、AI 标题、子代理名称或描述、相邻 Claude Desktop/Cowork `local_<id>.json` sidecar 的标题（需同时匹配 `sessionId` 和 `cliSessionId`）、`sessions-index.json`，以及前 20 条记录中首个用户输入的第一行。消息数只计可见记录。Token 合计按 API 请求取最后一次 usage，缓存读写计入输入（顶层 `cache_creation_input_tokens` 缺失或为 null 时回退求和 `cache_creation.ephemeral_5m_input_tokens` + `ephemeral_1h_input_tokens`），并将 `usage.iterations[]` 中 `type == "advisor_message"` 的用量计入总计并按其独立模型归属，不重复计算常规 `message` iteration。

Qoder 与 Qoder CN 沿用单根目录 `projects/` 布局和上述转录读取规则；assistant 消息标记为 `qoder` 或 `qoder-cn`。

#### Pi 与 oh-my-pi

Pi 会话文件必须以 `session` 头记录开头（oh-my-pi 允许在 `session` 之前出现 `title` 记录）。Pi 只读取当前活跃分支：从最后一条带 id 的记录沿 `parentId` 回溯，被放弃的分支不进入导出、搜索或计数；没有 entry id 的旧格式按文件顺序读取。工具结果合并到对应的工具调用，保留状态和 `details`；bash 执行按退出码和取消标记设置状态。只保留 `display` 为 true 的自定义消息。Token 按消息记录，输入包含缓存读写。标记为 `totalFromProvider: false` 的本地估算费用不计入已记录费用。没有可见消息的会话不列出。标题依次取 `session_info` 名称、`title` 记录、会话头 `title` 和首条用户消息。超过 256 KiB 的文件在列表阶段只读取首尾，消息数为未知。

oh-my-pi 沿用 Pi 的规则；assistant 消息标记为 `omp`。会话文件旁同名目录中的子代理和 advisor 记录作为独立会话列出，以记录头的 `id` 标识，不关联父会话。

#### Gemini CLI

Gemini CLI 列出 `tmp/<项目>/chats/*.jsonl` 和旧格式 `*.json` 会话，以及 `chats/<父会话 ID>/` 下的子代理会话。旧 `.json` 会话恢复后改写为 `.jsonl` 时，只读取 `.jsonl` 文件。没有 `sessionId` 的文件和没有消息的会话不列出。JSONL 记录按顺序回放，包括 `$set`、`$patch` 和 `$rewindTo` 更新。工作目录取自 `tmp/<项目>/.project_root`。标题依次取会话 `summary`、首个不以 `<session_context>` 或 `<hook_context>` 开头的用户输入。用户文本优先取 `displayContent`。思考摘要作为推理内容，工具调用的结果取自调用记录或后续的 `functionResponse`。输入 token 包含缓存和工具调用提示 token，输出合计包含思考 token。子代理会话单独列出，不关联父会话。

#### DSH

DSH 每个会话目录只读一个日志：在 `session.jsonl`、`session.v<N>.jsonl` 和 `.jsonl.zstd` 中先比格式版本，同版本未压缩优先于 `.zstd`，再比修改时间，取最新的。日志只有位于 DSH 按其自身工作目录和会话 ID 推导出的目录时才计入。会话头无效、序号不连续的日志和没有消息的会话会跳过。末尾仍在写入的记录或 zstd 帧会被忽略；压缩日志的 raw 导出写入解压后的 JSONL。分叉会话不包含从父会话继承的事件。没有最终消息的流式步骤按其分块重建。工具结果合并到对应的工具调用，保留状态和元数据。附件与记录的 SHA-256 摘要和大小一致时才读取图片；图片全部不可用的消息显示 `Image attachment unavailable`。标题依次取会话标题、子 agent 标签、首条用户消息、继承的标题和工作目录名。输入 token 包含缓存读写，输出 token 包含推理。不估算费用。

#### Dim

Dim 以只读方式读取 `~/.dimcode`、`~/.dimcode-alpha` 与 `~/.dimcode-nightly`（或单独由 `DIMCODE_HOME` 指定目录）下的 `rust/dimcode.sqlite`，同 ID 按较新更新时间去重并兼容不同 schema 版本。时间线同时解码 `encoding: "event"` 与流式 `encoding: "output"`，默认读取 `main` 分支（缺省回退首个分支）。跳过仅含运行时 `blocks` 的 `input/message`，剥离尾部 `<dim-*>` 上下文块和 T3 ACP 包装标签，被截断的自动标题回退到首条清洗后的用户消息。工具调用在 `step/tool-use`、`step/tool-call` 与 `step/model-content` 间按 `call_id` 去重，保留 `structuredContent`/`effects`/`backgroundTask` 元数据以供离线 HTML 和 TUI 可视化渲染；`providers` 表仅读取 `displayName`，不读取凭据。`leader_session_id` 与 `agent` 工具建立父子会话关联。输入 token 包含缓存读写，输出按 `completionTokens - reasoningTokens` 拆分避免重复计入，仅记录正值 USD 费用。不支持 raw 导出。详见 [Dim Provider](dim.md)。

#### DeepChat

DeepChat 支持当前 `agent.db` 中的已保存会话（含已迁移的历史会话、ACP 会话和子会话），忽略草稿、没有消息的会话和父会话链成环的会话。更新时间取会话、消息、消息块和用量记录中的最新时间。支持列表、查询、搜索、统计、collect，以及 print / JSON / Markdown 导出。优先读取结构化消息，缺失时回退到 `content`，纯文本 `content` 作为正文。保留正文、思考、计划、图片和工具记录，其他带文本的消息块转为正文，压缩提示不进入 collect。引用的会话、附件路径和链接写入正文，可被搜索；JSON 另外保留附件和链接记录。不读取附件实体或外置工具输出文件。Token 优先取自 `deepchat_usage_stats`，缺失时回退到消息元数据，缓存 token 不超过输入 token；不提供计费金额。

暂不支持 SQLCipher 加密库、旧版 `chat.db` 直读和 raw 导出；不会执行 DeepChat 的迁移或 Tape 恢复。`DEEPCHAT_USER_DATA_DIR` 可用于指定自定义用户数据目录。

#### Cherry Studio

Cherry Studio 支持当前 2.x 数据库中的普通聊天和 Agent 会话（含已迁移历史），可用于列表、查询、搜索、统计、collect，以及 print / JSON / Markdown 导出。普通聊天仅包含当前选中的根到叶路径，其他分支和多模型并列回复不进入导出、搜索或计数；虚拟根、非用户或助手的记录，以及既无内容也无用量的消息不计入；没有消息的会话不列出。Agent 会话按时间排序，并从 workspace 获取工作目录；普通聊天不推断工作目录。已删除的会话和消息不会导出。文件块转为图片或 `Attachment:` 正文，压缩摘要转为正文。缺少 token 总数时由明细求和，并记录推理 token；以 USD 记录的费用计入成本。未命名会话依次使用首条用户消息和 `Cherry Studio` 作为标题，更新时间取最后活动时间。

正文、思考、工具调用及结果、代码和翻译会转换为统一格式。JSON 保留附件引用和控制事件，压缩摘要与内部事件不进入 collect 或搜索。Token 来自消息统计；各币种费用仅在 JSON 中保留，不换算或汇总计费金额。不读取附件实体、SDK 日志，也不执行应用迁移。暂不支持 1.x IndexedDB/Redux 原始数据和 raw 导出。

#### MiniMax Code

MiniMax Code 支持当前 CLI 已迁移展示消息的列表、查询、搜索、统计、collect 及 print / JSON / Markdown 导出。排除没有消息行的会话、隐藏的根会话及 peek/channel/cron 内部会话，保留隐藏的子会话和归档会话。无标题时使用第一条非自动用户消息，更新时间包含消息和 token 用量时间。正文按数据库消息行顺序读取，保留文字、思考、工具状态/结果和附件引用，附件和消息错误也转为文本。压缩和审查事件保留 user/assistant 角色并加上 `Context compacted` 等标签，会进入搜索和 collect；系统事件和权限响应不进入。工具结果带 `isError` 或 `error` 时标为失败，task 工具只对应一个子会话时记录 `subagent_id`。会话模型来自会话元数据，缺失时显示未知。token 用量来自 `local_runtime_token_usage`：会话统计计入所有记录；一个 turn 只有一个模型时，模型、token（含 reasoning）和记录的 USD 费用挂到该 turn 最后一条 assistant 消息。不推算费用。

自定义 profile 或其他目录需显式设置 `MINIMAX_DATA_DIR`。不读取模型上下文 JSONL、附件实体，不执行迁移或恢复已回退删除的正文；暂不支持 raw、旧存储直读和桌面端数据。尚未完成迁移或损坏的会话会报告错误，不会被当成空会话。实现与验收范围见 [MiniMax Code 功能设计](minimax.md)。

#### Antigravity CLI

Antigravity CLI 支持列表、查询、搜索、统计、collect 及 print / JSON / Markdown 导出。数据库以只读方式打开，只解码用户输入（含分段文本和上下文 URI）、助手文本与推理、API 错误通知、自动化通知、标题更新、工具调用、已知工具结果、显式错误、步骤时间和 token 用量对应的 Protobuf 字段。步骤类型 132、8、21、38 的已知结果文本保留在 `output`；来自 `error_details` 或步骤载荷的显式错误将工具状态设为 `error` 并保留 `error`，其余数值状态仍为 `unknown`，元数据保留原始步骤类型和状态。无错误的 `swarm add` 调用将生成的 `conversation_id` 写入消息 `subagent_id`；纯工具派发或空内容已知步骤静默省略，其他无法识别的步骤跳过。自动化通知（步骤类型 101）使用 `system` 角色，导出与搜索保留、collect 自动排除。没有步骤的数据库不列出。标题依次取最后一次标题更新、摘要标题、子会话 `agent_name`、首条用户输入和首条自动化通知。没有原生时间的步骤使用有效的正数摘要更新时间或数据库修改时间，并标记为推测时间，collect 排除这类消息。重试中重复的用量只计一次，挂到下一条助手消息；最后一步之后的用量生成一条只有用量的助手消息。输入包含缓存 token，会话输出包含推理 token；不估算费用。摘要没有有效工作区时，从 trajectory 元数据读取工作区；存在多个本地工作区时，依次按 `history.jsonl`、用户上下文和工具入参、父会话工作区选择活跃目录，最后回退到首个本地 URI。主请求用量没有模型 ID 时使用步骤模型的 API 名或展示名，重试缺少模型身份时保持未知。不支持 raw 导出。步骤格式错误或表结构不支持时，只有该会话读取失败。详见 [Antigravity CLI 读取规则](antigravity-cli.md)。

#### OpenCode 与 ZCode

OpenCode 支持旧版 SQLite 和 2.x `session_v2/session_message`。新旧表共存时同 ID 优先新版。`migration.v1-v2` 完成前，OpenCode 尚未复制的旧版会话继续列出；完成后只读新版，V2 中已删除的会话不会重新出现。没有可见消息的会话不列出，消息数只计可见消息。标题为空时使用首条用户文本，再没有时为 `Untitled Session`。新版消息按 `seq` 排序。图片附件转为 image part；其他附件、`@agent`/`@skill` 提及、错误以及系统、压缩和切换记录转为带标签的文本。只有消息 JSON 无效或 assistant 的 `content` 不是数组时整条 V2 会话读取失败，其他异常字段置空。输入 token 包含缓存读写，输出 token 包含推理；旧版父会话累加后代会话的用量。ZCode 使用旧版读取器，排除 `subagent_child` 会话，保留 plan 和图片 part。合成输入、系统/技能、压缩与 shell 记录不进入 collect。自定义或 channel 数据库使用 `OPENCODE_DB` 指定，显式路径缺失不回退，`:memory:` 不可用。不打开附件引用的文件。运行中和归档记录仍可读取，待投递 inbox 不计入会话。raw 仍是标准化 `.raw.json`，不是 OpenCode import 文件。详见[功能设计与验收范围](opencode-v2.md)。
