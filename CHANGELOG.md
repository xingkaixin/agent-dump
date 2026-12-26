# Changelog

[中文](docs/zh/CHANGELOG.md)

## [Unreleased]

## [1.3.1] - 2026-12-26

### Added

- Add the **Pi Roam** provider (`pi-roam://<session_id>` for main sessions and `pi-roam://<session_id>.<conversation_id>` for subagent sessions) with read-only SQLite access to `server/store.sqlite` and `workers/<id>/store.sqlite`, `PI_ROAM_DATA_DIR` override and platform defaults, fork subagent deduplication, `pi__subagents__tools__*`/`codemode` parent linking, and message cleanup (#668).

### Fixed

- Fix `DiscoveryCache` symlink guard walking above provider roots so shared symlinked ancestors (such as `/tmp`) no longer disable discovery caching (#675).
- Add `Retry-After` backoff and transport timeouts to `collect` LLM requests for resilience on unstable networks (#671).
- Check parseable `COLORFGBG` before probing OSC 11 and tighten the OSC 11 probe timeout from 1000 ms to 80 ms so non-OSC11 PTYs do not stall on startup (#672).

### Changed

- Accelerate SQLite, Cursor, Desktop, and Pi Roam discovery and `stats`: add per-session fingerprints, isolated cache invalidation, and bulk SQL usage extraction across OpenCode/ZCode, Cursor, Cherry Studio, DeepChat, and MiniMax; stream Cursor `composerData`/bubble rows, OpenCode legacy facts, and Cherry summaries with zero-DOM visitors; pool SQLite connections via `Readers` and eliminate correlated subqueries and full-table sorts; and prune, parallelize, and cache Pi Roam worker discovery with per-session catalog digests (#673, #677).
- Accelerate file-based providers, search/query, MCP, and paginated reads: eliminate quadratic tool/patch/child scans in Codex and Gemini CLI; push down `Window::Updated` pruning and zero-DOM metadata streaming in Kimi, Kimi-Code, DSH, and Grok (#675); bulk-clear or parallel-rebuild FTS5 indexes, use `json_each` covering-index lookups, push down `role:`/`limit:`/`path:` filters, and route keyword+facet queries through `search_with_facets` (#674); and add SWAR ASCII search, checkpointed giant-message pagination, a bounded offset-indexed CLI cursor disk cache, and persistent `SessionCache`/`SearchIndex`/discovery state with streamed JSON envelopes in `agent-dump mcp` (#676).
- Speed up `collect`, HTML/raw export, and the `browse` TUI: prune post-`until` sessions, schedule largest files first, parallelize `--emit-bundle` writes, and pipeline reduction with a shared logger and worker pool (#671); stream HTML export directly through `BufWriter` with bounded single-pass `safe_line_limit`, `content-visibility`, and 128 KiB raw copies; lazily wrap TUI reader chunks and expanded tool groups, cache browse list entries, and export directly from loaded session data (#672).
- Refine offline HTML export and website typography (fallback font metrics, `mono-500` preload, hierarchy, and measure) and polish landing-page overlay scrollbars, edge fades, dark surface `color-scheme`, and Capabilities Collect status sync with Playwright E2E coverage (#669, #670).

## [1.3.0] - 2026-12-21

### Added

- Add recorded token and cost rollups (input, output, cache read/write, total tokens, and recorded USD cost with explicit unpriced-session counts), `--group-by <provider|model|day|week|month|session>` views, and a persistent SQLite usage cache (`usage-cache.db`, refreshed in parallel during `stats` and `reindex`) to `agent-dump stats`, with per-message multi-model attribution and additive schema v1 `--json` fields (#665).
- Add standalone, zero-network HTML5 export (`--format html`) for full sessions and `--message` excerpts with collapsible tool calls, reasoning traces, and plans, turn navigation, light/dark themes, and XSS/bidi-control escaping, plus `--open` browser preview (at most one tab on batch exports; warns without failing in headless environments) (#664).
- Redesign the `browse` session reader and interactive `config edit` TUI to clarify keyboard focus, marked sessions, search matches, and active export scope, group shortcuts by task, keep config fields visible while editing with masked API keys, and support left/right arrow selection on horizontal choices (#634).
- Reconcile Codex `event_msg.item_completed` tool completions across V8 exec calls, async cells, wait calls, and background PTYs; preserve MCP server namespaces; parse `response_item.agent_message` and user/plan/yield images; detect nonzero exit codes and JSON tool errors; track `thread_settings_applied.model`; and skip replayed parent titles on forked subsessions (#640).
- Parse Antigravity CLI step 15 planner reasoning, step 101 swarm/task system notifications (excluded from collect and used only as fallback title), and step 17 API error notices, while filtering out non-positive Go zero timestamps in favor of positive step times or file mtime (#636).

### Fixed

- Auto-detect terminal background color via OSC 11 with a DA1 sentinel on Unix (falling back to `COLORFGBG`) so light-background terminals without `COLORFGBG` (Ghostty, macOS Terminal, WezTerm, Alacritty, Kitty, VS Code) automatically pick the light TUI palette (#635).
- Read OpenCode V2 `session_part` rows (#637); link parallel Grok subagents, normalize Grok search tools, and use `timestamp_us` (#638); support Pi/oh-my-pi `context_edit` (including large-file active-branch title/model resolution), reasoning usage, codemode calls, and error turns (#639).
- Strip T3 Code user prompt wrappers (ignoring tags inside Markdown code spans), ignore Claude Code `<synthetic>` models and link parallel subagents, normalize DeepChat `imgcache` references, spawns, and error blocks, and bump parser cache/search index signature versions (#641).

### Changed

- Accelerate discovery, indexing, queries, and MCP loops: add a persistent incremental SQLite discovery metadata cache with namespaced keys and symlink guards (#631); upgrade search index schema to v7 (`detail=column`, `tokenize='ascii'`) with parallel Rust trigram and CJK tokenization/deduplication and scope-invariant BM25-style ranking (#630); pre-filter facet-only queries by path before indexing (#644); push `Window::Updated` cutoffs and zero-DOM streaming or batched scans into Codex, Claude Code, Grok, DeepChat, Antigravity, Cursor, SQLite, Cherry Studio, and Gemini CLI discovery (#632, #649, #660, #663, #666); and cache resolved sessions and revisions in the `mcp` server loop (#650).
- Refactor shared core and provider helpers: share path containment, file timestamp, SQLite cache bootstrap, and serde streaming helpers, make provider registry and open factories infallible, extract `browse` reload/rescan helpers, and route transcript rendering through `write_transcript` (#645–#647, #658, #659, #661).
- Refresh EN/ZH/JA landing-page guides for subcommands, MCP, `--emit-bundle`, and `--frontmatter`/`--readable-names`, fix a broken Obsidian guide anchor, sync `llms.txt`, add optional tactile Web Audio feedback with a header toggle, and harden keyboard/ARIA accessibility (dark-surface focus and contrast tokens, focusable command boxes and guide tables, shared pause controls, live regions, stable `aria-pressed` toggles, and roving-tabindex tablist navigation) (#643, #648, #652, #653, #655–#657).
- Drop macOS runners on PR CI while keeping macOS arm64 on `main` and full release matrix verification (#642); update Rust, Python (`ty`), Web (`astro` 7.5.2, fonts, `pnpm`), and GitHub Actions dependencies (#627–#629, #633, #654).

## [1.2.14] - 2026-12-11

### Added

- Add a built-in local stdio MCP server (`agent-dump mcp` / `--mcp`) with zero new external dependencies, exposing 5 tools (`list_sessions`, `search_sessions`, `head_session`, `read_session_page`, `get_message_context`) over line-delimited JSON-RPC 2.0 (`2024-11-05` and `2025-06-18`) returning schema v1 envelopes while keeping Provider sources read-only (#621).
- Add structured query filters (`file:`, `model:`, `has:error`, `has:subagent`) in `--query` and `agents://` query URIs backed by SQLite search index schema v6 (`session_facets` table with automatic rebuild and in-process fallback parity), plus the `--here` shortcut (`path:.`) across query-capable commands (#622).
- Add deterministic `collect --emit-bundle --output <DIR>` input packs that pre-slice visible `user`/`assistant` text by local activity date into `units/<YYYY-MM-DD>/...`, `INSTRUCTIONS.md`, and `manifest.json` with SHA-256 checksums, `<uri>#msg-<N>` locators, coverage gaps, and path/symlink/`0700`/`0600` safety guards; upgrade `skills/agent-dump/SKILL.md` with task-driven agent recipes (#623).
- Upgrade the `browse` TUI reader with an interactive top Filter Strip (`.` for `--here`, `f` for `has:error`, alongside `p`/`d`/`s`), compact one-line tool summaries (`✓`/`✗`/`·`) with per-block `Enter` expand/collapse, one-key cited Markdown copy (`C` with `source: <uri>#msg-<start>-<end>` via OSC 52), width-adaptive model hints, and stronger User/Assistant role contrast (#624).
- Add opt-in Markdown export flags `--frontmatter` (losslessly YAML-quoted frontmatter for sessions and `--message` excerpts) and `--readable-names` (deterministic collision-resistant `<YYYY-MM-DD>-<slug>~<hash16>` filenames), both off by default with format-aware conflict validation (#625).

### Changed

- Extract 19-provider discovery paths and reading rules into bilingual `docs/providers/README.md`, unify `README.md` and `README_zh.md` around subcommand-first examples, and prune redundant agent instructions and unused web update flags (#613, #625).
- Upgrade the landing page and guide library with dual-audience Quick Start, interactive Workbench preview, AVIF/WebP hero/footer visuals, mobile web adaptation, and SEO/conversion improvements, adding EN/ZH export guides for Cursor, Gemini CLI, OpenCode, and Cherry Studio plus JA guides for Cursor and OpenCode (#605–#607, #611, #619, #620).
- Restore Windows Cargo caching and add `mbx` incremental build caching in CI; update Rust, Python (`ty` 1.0.0, `ruff`), web (`astro`, `tailwindcss`, `@playwright/test`, `sharp`), and GitHub Actions dependencies (#608–#610, #614–#618).

## [1.2.13] - 2026-11-24

### Changed

- Reduce CLI latency, peak RSS, and release binary size without changing observable behavior: enable thin LTO, single codegen unit, and symbol stripping in the release profile (~21.5% smaller binary); replace DOM-heavy scans with a 64 KiB backward scanner for Codex recent sessions (up to ~83% lower peak RSS on large JSONL) and zero-DOM serde visitors for Codex and SQLite V2; batch FTS5 updates into a single transaction with `ByteBudget`-bounded concurrent reads; and stream JSON and Markdown exports directly through 64 KiB buffered writers. Paired benchmarks showed 1.5x–2.4x speedups across list, stats, search, export, and collect (#603).
- Replace React interactive islands on the landing page with native Astro and vanilla TypeScript components, split landing CSS from guide CSS, and minify inline JSON-LD, cutting landing JavaScript transfer by ~96% and total transfer by ~55% (#603).
- Add Japanese translations for the Codex and Claude Code export guides with partial-locale fallback, refine English guide SEO metadata, document normalized JSON export fields and `--format raw`, and add footer author blog links, `Person` JSON-LD metadata, and Chinese guide further-reading links (#601, #602).
- Update Rust dependencies (`rusqlite` 0.43, `nix` 0.32, `jiff` 1.0.1, `regex` 1.13.2) (#598–#600).

## [1.2.12] - 2026-11-20

### Added

- Filter list, search, browse, interactive, and stats by `--since`/`--until` local dates (`YYYY-MM-DD` or `YYYYMMDD`), matching collect precedence: explicit dates override `--days`, `--since` alone ends today, and `--until` alone starts on the 1st of that month. Invalid dates or `since > until` fail with exit code `1` (#590).
- Filter `--read` pages by `--since`/`--until` local dates. Undated and inferred-time segments are excluded, original message positions and locators are preserved, and cursors carry the date filters. Date filters cannot combine with `--details`, `--cursor`, or `--read-prompt` (#595).
- Show focused, localized `--help` for each subcommand with usage, accepted options, constraints, and examples. Conflict diagnostics now name the conflicting flags or active mode while keeping exit codes and output streams unchanged (#588).
- In `--browse`, press `r` to refresh discovery in place, `Y` to copy the focused message text or previewed excerpt through OSC 52, `p` to cycle the Provider filter, and `d` to cycle the lookback window (#593).

### Fixed

- `--browse --time-field created` now sorts, groups, and displays row times by creation time instead of update time (#589).

### Changed

- Discover sessions from multiple Providers in parallel while keeping diagnostics, failures, and errors in Provider registry order; `list`/`stats` across all Providers ran about 1.4x faster in paired benchmarks (#587).
- Route searches containing `i`-terms, Unicode case-folding variants, mixed CJK and Latin terms, or short plus long terms through FTS5 with BM25 ranking instead of full scans. The search index schema moves to v5 and existing indexes rebuild automatically; warm reads use WAL without taking a write transaction (#591).
- Guard English and Chinese locale catalogs for key parity, placeholder consistency, and references from Rust source (#592).

## [1.2.11] - 2026-11-17

### Added

- Save collect handoff prompts directly with `--collect --emit-prompt --output <PATH>`, avoiding truncated runner output. File writes are atomic, directory targets get a dated filename, and task metadata retains the query filters (#579).
- Statically validate saved handoff prompts with `--collect --verify-manifest <FILE>`, optionally returning JSON, without loading config or discovering Providers. Check the end marker, duplicate JSON keys, candidate counts, unique session URIs, Unicode lengths, and read command identities before reading transcripts (#580).

### Changed

- Clarify handoff pagination, cursor-only continuation, and fragment-relative `text_spans` slicing in prompts, READMEs, and Agent recipes. Document reading every candidate before filtering and reusing past engineering corrections through search and cited exports (#581).
- Reduce repeated copying when scanning long Codex JSONL records and reading paginated transcripts, skip an unused Codex tail projection, and reuse HTTP connections across collect phases (#583).
- Throttle collect scan progress for large session sets (#579).
- Generate Cloudflare Build Output v1 for landing-page deployment with `cf 1.0.0-rc.0`.
- Update Rust dependencies, including Jiff 1.0, Python development tools, Astro, Playwright, pnpm, and CI setup actions (#584, #585).

## [1.2.10] - 2026-11-15

### Added

- Discover isolated Antigravity ACP conversation stores managed by T3 Code alongside regular Antigravity CLI sessions. Each store uses its own summary database; `T3CODE_HOME` selects a custom T3 base directory, and `AGY_CONVERSATIONS_DIR` keeps explicit source selection (#570).

### Fixed

- Antigravity CLI: recover missing workspaces and primary model names from native metadata, resolve the active directory when a session has multiple workspaces, preserve segmented user input and context URIs, and use child agent names as fallback titles (#570, #571).
- Antigravity CLI: preserve known tool results and explicit errors, and link children created by successful `swarm add` calls. Unknown numeric tool statuses remain `unknown` (#571).
- OpenCode V2: link `task` and `subagent` children from either `sessionId` or `sessionID`, and preserve `invalid` tool errors (#571).
- Kimi-Code: mark compatibility tool results beginning with `<system>ERROR:` as failed. DeepChat: decode JSON-encoded tool responses before export (#571).
- Full-text search includes distinct tool errors alongside inputs and outputs. Upgrade the search index schema so existing indexes rebuild with the corrected content (#571).

### Changed

- Update Rust dependencies, rusqlite, Python development tools, web runtime packages, Playwright, and the GitHub Release action. Align Astro's runtime dependencies and update the renamed ty lint rule (#572–#577).

## [1.2.9] - 2026-11-11

### Changed

- Redesign the session reader: sessions are grouped by day, runs of tool-only messages are folded, and the top bar shows position, hits, and context-aware key hints. Moving up from the bottom of the list no longer pins the selection to the last row. Session bodies load after navigation settles and only visible messages are wrapped, so long sessions no longer stall the list (#566).
- Collect discovers sessions within the Updated window, so sessions whose `updated_at` precedes the start date are no longer read (#567).
- Speed up parallel session reads by disabling SQLite allocator statistics, which serialized readers on a global mutex; the sdist carries the cargo config so wheels built from it keep the flag. Text without tags skips tag patterns, and compressed Codex rollout scans prune records early (#567).
- Collect-only options outside collect mode produce a warning instead of being dropped silently (#568).
- Model collect session reduction as one explicit state per session (#568).
- Update landing-page agent logos to current upstream product marks (#559).
- State product principles and non-obvious constraints in `AGENTS.md` (#558).
- Update Rust dependencies, maturin, ty, web runtime packages, and GitHub Actions (#560, #562–#565).

### Fixed

- Codex: a user reply after an assistant message that closed a proposed plan was consumed as plan feedback and lost; it now stays a message (#568).
- Claude Code: `created_at` comes from the first dated record. A first line without a timestamp, such as a mode record, made it fall back to the file modification time and pushed `updated_at` past the last record (#567).
- `--config view` exits 1 with an error for a config that is not valid TOML, instead of showing defaults with exit code 0 (#568).
- The reader's partial results marker stays in the top bar instead of vanishing on the first selection change (#568).
- An `agents://` query URI is no longer reported as ignored in interactive mode, where it is applied (#568).
- Text `--list` and `--stats` exit 1, like `--json`, when the provider named in the query cannot be read and nothing else matches (#568).
- An invalid `--format` in interactive mode is a usage error with exit code 2 instead of an unexpected error with exit code 1 (#568).

## [1.2.8] - 2026-11-06

### Changed

- Codex finds subagents from thread ids the parent rollout mentions, or from threads created during its `spawn_agent` and `spawn_agents_on_csv` calls, instead of decoding the header of every rollout. With about 4.5k compressed rollouts, that index took about 16s on every export and search signature. Subagents the parent never references, such as guardian approval reviews, are no longer merged into the parent, and cache and search signatures check only the parent rollout (#556).
- Model the session reader's help and input editing as one exclusive overlay (#555).
- Keep only tests that guard product rules and release assumptions, and remove duplicate lint and check recipes (#554).

## [1.2.7] - 2026-11-03

### Changed

- AI collect summarizes chunks and session merge batches from one pool capped by `summary_concurrency`, merges group batches of the same level concurrently, and requests final report parts concurrently, so long sessions no longer leave workers idle (#552).
- Search reads fallback candidates and locates hits in parallel (#551).
- Subset landing page fonts into preloaded core files and on-demand extension files, cutting preloaded fonts per page from 97,920 B to 53,408 B (#542).
- Remove redundant labels and copy from the landing page (#535).
- Fix README, npm README, and provider docs that contradicted the code and CLI contract (#541).
- Build release binaries once per OS, run CLI contracts against them, skip unrelated PR jobs behind a single `CI OK` check, and wait for native npm packages together during release (#547).
- Add a sequential I/O benchmark (#550).
- Update Rust dependencies, rusqlite, Python development tools, Astro, web runtime packages, and GitHub Actions (#536–#540, #543–#546).

## [1.2.6] - 2026-10-21

### Fixed

- Stop trusting the emSign ECC Root CA - G3 in AI collect HTTPS requests by updating bundled `webpki-roots` and `rustls-webpki`, following the leaked eMudhra intermediate CA keys (#533).

### Changed

- Replace differential CLI tests against the frozen Python 0.15.9 reference with default Rust contracts that assert output, exit codes, and unchanged sources; remove the differential test configuration (#531).
- Split long CLI command, collect, and URI workflows into steps, rename the browse workflow module, and wrap lines longer than 100 columns (#530, #532).
- Use `mod.rs` for every module directory and deny `clippy::self_named_module_files` across the workspace (#530).
- Slim `AGENTS.md` to constraints and document routing, and move the landing-page guide to `web/README.md` (#529).
- Update Rust dependencies, Python development tools, Astro, Base UI, and Playwright (#525–#528).

## [1.2.5] - 2026-10-17

### Added

- Read sessions from Kimi-Code, Qoder, Qoder CN, oh-my-pi, Grok, Gemini CLI, Antigravity CLI, Droid, and DSH, with source roots and reading rules aligned with CodeSesh (#516–#522).
- Decode every complete frame of `.zst` and `.zstd` sources in raw exports, leaving out a frame that is still being written (#522).

### Fixed

- Accept CodeSesh source variables and default locations for Cursor, Pi, Cherry Studio, and MiniMax; trim and expand path variables; strip `system-reminder` and slash-command wrapper tags from transcripts except MiniMax Code (#507).
- Claude Code: list subagent transcripts as separate sessions linked from the parent tool call, keep TodoWrite calls and tool-result images, count each API request's usage once, and skip sessions without visible messages (#510).
- Codex: read archived and `.jsonl.zst` rollouts, follow Codex tool identities for built-in and code-mode calls, drop injected context, and count token deltas, remote compaction, and subagent usage once (#515).
- Cursor: key sessions by composer id while resolving legacy `cursor://<requestid>` URIs, read subagent chats listed by the composer, and take the working directory from the workspace that lists it (#513).
- OpenCode and ZCode: follow the V1-to-V2 migration cursor, convert plan, image, and attachment parts, skip subagent and orphaned children, and count cache and reasoning tokens (#512).
- Kimi: discover `state.json` sessions, read `StatusUpdate` token usage including subagent wires, join multi-part user text, and keep context tool calls without `type` (#508).
- Pi: export only the active session branch and take titles, message counts, and usage from it (#509).
- MiniMax: list child and non-empty sessions, and read event labels, tools, and turn usage (#514).
- DeepChat and Cherry Studio: skip empty, looping, and deleted records, keep references, attachments, and compact summaries as text, and read token usage and costs (#511).
- Skip files modified before an update-time window starts, so `--list -d 1` no longer decodes every compressed Codex rollout (#523).
- Bound reader cache memory with a 128 MiB budget of serialized payloads, and limit search-index updates to one session read per CPU with batches committed at 64 MiB of text (#505, #506).

### Changed

- Replace outdated Codex and OpenCode differential cases with Rust behavior contracts (#512, #515).

## [1.2.4] - 2026-10-15

### Added

- Configure AI collect reasoning with `[ai].reasoning` and deep-merge vendor-specific request options through `[ai.extra_body]`, preserving these settings when editing configuration (#502).

### Fixed

- Retry OpenAI-compatible requests when default thinking, temperature, or token-limit parameters are rejected, while preserving explicitly configured request options; extract Anthropic text replies after thinking blocks (#502).

### Changed

- Redesign the landing page with the Forest theme and refresh website and GitHub social preview images (#503).

## [1.2.3] - 2026-10-11

### Fixed

- Order unfiltered lists and interactive selection by update time, while keeping the statistics day window based on creation time (#482, #500).
- Protect every Provider source from export, collect, and search-index writes, even when that Provider is outside the selected scope (#483).
- Continue discovering sessions after unreadable subdirectories and recover the last parseable JSONL record in large files (#481, #493).
- Preserve Kimi string replies and all text parts in context and wire input; use the latest Codex cumulative token snapshot and keep pending plans across subagent notices (#487, #488, #494, #498).
- Skip malformed Claude index summaries, preserve failed tool-result status, reject deleted legacy SQLite sessions, and filter unsupported MiniMax sessions before storage checks (#479, #485, #490, #495).
- Avoid trigram filtering for unstable Unicode case folds and include tool state when searching with role filters (#484, #492).
- Report partial reads in context JSON, align prompt handoff rules for undated text, and reject final reports and URI summaries truncated by LLM token limits (#486, #489, #496).
- Bound JSON diagnostic recursion, reject corrupt npm tar entry sizes, and resolve staged-binary validation paths independently of the script invocation path (#477, #478, #480).
- Correct the landing-page JSON demo and show all Providers when reduced motion is enabled (#491, #497).

### Changed

- Replace stale Python differential cases with Rust behavior contracts where needed; document the historical reference as a comparison tool rather than a behavior baseline (#476, #499).
- Update GitHub Actions, Python development tools, Rust dependencies, and Astro dependencies (#472–#475).

## [1.2.2] - 2026-10-10

### Changed

- Make terminal reader switching more responsive for large sessions by skipping snapshot hashing when locating search hits, returning early without a query, and coalescing queued navigation keys into one selection change (#470).

## [1.2.1] - 2026-10-08

### Fixed

- Exclude collect text without a reliable activity timestamp from date-filtered reports and prompt handoffs without reporting coverage gaps or changing the exit status (#462).

### Changed

- Rank full-text index hits before loading transcript text and refresh unchanged index last-seen times daily to reduce sorting and write overhead (#463).
- Reuse session data for exports and message locators, write batch exports on the worker pool, and retain only discovery fields needed from later records (#464–#466).
- Reduce per-character copying in rendering and JSON parsing, and normalize only the query evidence window when building snippets (#467, #468).
- Shorten the CI critical path, improve Windows build disk usage, and explicitly close loopback LLM test connections (#457–#461).

## [1.2.0] - 2026-10-06

### Breaking Changes

- Match `--query` keywords and `agents://` `q` values as whitespace-separated literal terms, requiring every term instead of one contiguous phrase (#442).
- Default the `--days` window to session update time in list, search, browse, and interactive modes. Pass `--time-field created` to retain creation-time filtering (#444).

### Added

- Search across sessions from the terminal reader, navigate matching messages, preview nearby context, and export the selected excerpt with source locators and revision checks (#440).
- Add subcommand aliases such as `list`, `search`, `browse`, `export`, `read`, and `collect` while preserving existing option forms (#441).
- Mark sessions with Space for batch export in the reader; `--interactive` now opens the reader in a terminal and keeps numbered selection for pipelines (#443).

### Fixed

- Attribute collect report text to its actual activity date, split sessions spanning multiple days, and apply the same date filters to prompt handoffs (#439).
- Apply the configured output directory consistently to all file export formats (#444).
- Keep existing version 3 search indexes reusable, including indexes created by Python v0.15.9 (#450).
- Preserve the worker stop signal after a panic so parallel reads cannot hang (#453).

### Changed

- Reuse read-only SQLite connections, run collect reads and file discovery on a bounded worker pool, and reduce text-normalization allocations (#449, #451, #452, #454).
- Avoid storing duplicate normalized text in newly created search indexes and build trigram search snippets around highlighted matching evidence (#448, #455).
- Redesign the landing page with interactive CLI demos, installation choices, bilingual workflow guides, automatic initial language selection, and improved crawlability and conversion tracking; deploy static assets with the global Cloudflare CLI (#430, #434, #438, #446).
- Make historical Python differential checks opt-in, streamline redundant tests, manage development tools with mise, and reorganize project documentation around goals and architecture (#435–#437, #445, #447).
- Update Python development tools and web dependencies (#431–#433).

## [1.1.1] - 2026-10-03

### Added

- Add bounded session reads with `--read`, message and character budgets, role/text filters, revision-bound continuation cursors, and `--read-prompt` instructions for external Agents (#414).
- Add `--head --json` session metadata and `--providers --json` capability output without requesting full transcripts (#417).
- Export selected message context as JSON or Markdown while retaining the Session URI, revision-bound locator, original message range, and partial-source diagnostics (#418).
- Add `--time-field updated` to list, search, browse, and interactive selection to find recently active sessions; creation time remains the default (#419).

### Fixed

- Process all eligible collect conversation text through bounded chunks instead of truncating each session; disclose omitted sessions in partial reports and reject oversized model inputs explicitly (#415).
- Generate paginated collect handoff reads and require continuation through `has_more=false`, including long-message fragments and revision checks (#416).

### Changed

- Filter search scope before rendering and skip unchanged full-text index writes; stream revision hashing to avoid an extra serialized transcript buffer (#422–#424).
- Reuse terminal reader layout/search work and incrementally fold Claude Code and Codex assistant messages (#425, #426).
- Record synthetic performance measurements, including read-batch concurrency comparisons that retain the existing batch size (#422–#427).
- Clarify developer and Agent onboarding, CLI compatibility, and landing page workflows; migrate the macOS ARM64 artifact runner to macOS 15 (#420, #421, #428).

## [1.1.0] - 2026-09-30

### Added

- Add a read-only terminal session reader with `--browse`, query filters, responsive list/transcript panes, in-session search, tool details, URI clipboard requests via OSC 52, and session export (#412).
- Add `--json` output for list, search, statistics, and message context, with a versioned envelope, partial-result diagnostics, and unknown metadata represented as null (#410, #411).
- Add `--search --locate` message locators and URI `--message` context windows with `--before` / `--after`; reject stale locators when the transcript changes (#411).

### Changed

- Generate checksummed shell installer, Homebrew, and Scoop assets from verified release binaries and synchronize installation channels after publication; the same channels were also added to the existing v1.0.0 release (#409).
- Reduce Rust CI runtime with build caches, measured CLI test sharding, and timing reports while preserving the fixed Python 0.15.9 differential reference (#405).
- Update Astro, its React integration, and Wrangler (#406–#408).

## [1.0.0] - 2026-09-25

### Distribution update — 2026-09-28

- Add a checksummed shell installer, Homebrew formula, and Scoop manifest for the existing v1.0.0 binaries. No new product version or rebuilt artifacts.
- Add native installation commands and platform requirements to the English, Chinese, and Japanese landing pages.

### Breaking Changes

- Replace the Python distribution with a native Rust CLI. Wheels no longer include a Python import API or `python -m agent_dump`; existing API consumers must migrate to CLI subprocesses and JSON exports or pin `agent-dump==0.15.9` (#396).

### Changed

- Preserve session export, query, full-text search, stats, collect, and prompt handoff workflows across all ten providers; use Ratatui for interactive selection (#396).
- Share native binaries between pip wheels and npm platform packages, with installation verification on macOS arm64/x64, Linux x64 (glibc 2.17+), and Windows x64 (#396).
- Split the Rust workspace into CLI and core crates, freeze Python 0.15.9 as an isolated differential reference, and verify behavior with synthetic session data (#396).
- Improve startup and workflow performance: paired synthetic benchmarks measured version startup at 141.53 → 5.09 ms and batch JSON export at 905.94 → 367.69 ms; see [the benchmark report](https://github.com/xingkaixin/agent-dump/blob/24f826403f7160ba7330d8ed5ec5df538eb2237b/docs/benchmarks/rust-p6.md) for methodology and limits (#396).
- Update Rust dependencies, Python development tools, React, and Wrangler (#397–#403).

## [0.15.9] - 2026-09-24

### Added

- Support OpenCode 2.x `session_v2` / `session_message` storage across existing list, query, search, stats, collect, and `opencode://` export workflows; prefer V2 for duplicate session IDs while retaining legacy-only sessions, decode messages in sequence order, and preserve reasoning, tool states, and attachment metadata (#394)
- Support `OPENCODE_DB` for custom or channel databases, with explicit missing paths reported without fallback (#394)

### Changed

- Align default OpenCode database discovery with its XDG data location on all platforms while preserving legacy Windows and local development fallbacks; invalidate older search indexes for the updated message decoder (#394)
- Document OpenCode 2.x compatibility, database selection, collect boundaries, and normalized raw exports in the README files and agent recipes (#394); add matching npm usage examples

## [0.15.8] - 2026-09-21

### Added

- Add a read-only MiniMax Code provider for the current CLI's migrated SQLite display messages, with `minimax://` URIs and list, query, search, stats, collect, and print / JSON / Markdown exports; include visible conversations, child tasks, and archived sessions while excluding hidden and internal sessions (#388)

### Fixed

- Wrap long landing page installation commands on narrow screens while keeping the copy button accessible (#392)

### Changed

- Update Python development and packaging tools, React and its type definitions, and Wrangler (#389–#391)

## [0.15.7] - 2026-09-19

### Added

- Add a read-only DeepChat provider for saved sessions in the current unencrypted `agent.db`, including migrated history, ACP sessions, and subagent sessions; support list, query, search, stats, collect, and print / JSON / Markdown exports with `deepchat://` URIs (#384)
- Add a read-only Cherry Studio 2.x provider for ordinary chats and agent sessions with `cherry://topic-<id>` and `cherry://session-<id>` URIs; preserve the active chat branch, exclude deleted records, and support databases from before soft deletion was introduced (#385)
- Add English and Chinese Codex session export guides covering installation, session discovery, Markdown / JSON export, and missing-session checks, with links from the landing pages and README files (#386)

## [0.15.6] - 2026-09-13

### Fixed

- Preserve visible collect text within the 12,000-character per-session extraction budget and mark omitted text as truncated (#370)
- Retain discovery and query-filter read failures in collect reports, completion logs, and handoff metadata; preserve usable sessions from partially unreadable file providers (#371, #376)
- Apply `-query` filters consistently to collect execution, dry-run, and prompt handoff; reject invalid queries before scanning (#375)
- Read OpenCode and ZCode sessions from their recorded `source_path` without requiring a prior scan, and fail explicitly when that source is missing (#372)
- Project SQLite head metadata from discovery facts without rereading messages; leave unavailable facts unknown (#373)
- Invalidate SQLite payload caches and search indexes when the source database or WAL changes (#374)
- Allow URI file exports to continue after print read/render failures; return success when any requested output succeeds (#377)

### Changed

- Improve landing page loading with font and stylesheet preload hints, immediate hero text, and deferred WebGL initialization that pauses offscreen or in hidden tabs (#378)
- Update Python development tools, web dependencies, and GitHub Actions; remove redundant type checks and casts (#366–#369, #379–#382)

## [0.15.5] - 2026-09-05

### Added

- **Landing experience redesign and release updates**
  - Redesign landing page with an abstract WebGL session convergence matrix, dynamic laser search beam sweep, and universal protocol HUD indicators (#353)
  - Add user-facing "What's New" updates feed and standardized release guide documentation with multilingual support (#352)

### Fixed

- **Provider scoping before session discovery**
  - Scope and prune providers before initiating local session discovery in query and maintenance workflows, eliminating unnecessary provider scans and providing precise scope diagnostics (#357)
- **Collect partial failure resilience**
  - Preserve successfully collected sessions and record partial export failures when batch processing fails on individual sessions, preventing pipeline aborts (#356)
- **Unknown collect project segregation**
  - Separate sessions with unidentified or missing projects into distinct groups during collect reduction rather than coalescing unrelated sessions into a single group (#355)

### Changed

- Re-export structured LLM transport cleanly at internal boundaries (#362)
- Reuse shared coercion logic directly within the Pi provider (#363)
- Remove unused Cursor output parser legacy code (#358)
- Move test-only helpers out of production modules (#361)
- Streamline repository agent instructions (#354)
- Remove weak assertions and eliminate icon dependency implementation locks in tests (#359, #360, #364)

## [0.15.4] - 2026-09-01

### Added

- **Collect handoff prompt generation**
  - Add `--emit-prompt` option for `--collect` mode to output a self-contained, structured prompt containing safe read-only URI commands and candidate session manifests for external AI agents without requiring local LLM API configuration
  - Support `--save` alongside `--emit-prompt` to specify the absolute report destination path within generated prompt instructions
  - Support `--emit-prompt` through `--shortcut` presets for one-command external agent handoff workflows
- **Product landing page styling**
  - Add optimized section backgrounds with subtle grids, glow gradients, and terminal-inspired visual depth across landing page sections

### Fixed

- **Collect transcript extraction and outcome boundaries**
  - Extract only visible user and assistant dialogue during collect session processing, filtering out system messages, developer instructions, reasoning traces, plans, tool calls, and tool outputs
  - Restrict PM mode outcomes strictly to explicitly reported results in user/assistant conversations rather than inferring completion status from tool call traces
- **npm release verification and availability**
  - Poll and verify npm package availability and sha512 integrity for all native platform packages before publishing the CLI wrapper package, preventing 404 installation errors caused by registry replication lag
  - Output detailed progress during release smoke tests for `npx` and `bunx` package verification


### Added

- Add visit analytics tracking via Umami to the product landing page

### Fixed

- **Search and query correctness**
  - Isolate CJK tokens at mixed-text boundaries so FTS5 search indexing and snippet extraction accurately segment Chinese mixed with English or punctuation
  - Update all participating providers before querying a unified snapshot during cross-provider search, ensuring relevance scores are ranked on a single consistent corpus
  - Keep document body parsing outside SQLite write transactions to minimize write-lock duration and eliminate transaction contention during index updates
  - Preserve stable descending time order before applying query limits so top results consistently return the latest matching sessions
  - Derive provider aliases directly from the registry and strictly reject ambiguous or duplicated query URI parameters
- **Collect and AI summarization**
  - Preserve collect summary attribution (by date/project in PM mode, and per-session in INSIGHT mode) and reject payloads exceeding 64,000 characters with guidance to narrow scope
  - Preserve session facts and metadata before summary compression to prevent loss of critical context during hierarchical merges
  - Strictly validate and normalize structured LLM response fields (including string array types) and trigger corrective retries on malformed outputs
  - Unify collect summary request context and inject structured request dependencies cleanly across workflows
  - Strictly validate `exclude` configuration before collect and dry-run executions, rejecting broken TOML or non-array exclusion structures to prevent unintended exposure of excluded paths
- **Provider resilience and transcripts**
  - Parse legacy tool arguments in transcripts (supporting OpenCode, Claude Code, and related formats) so exports and search indexes do not drop tool arguments
  - Preserve user context discussion entries in Codex transcripts without accidental filtering
  - Isolate malformed index entries in Claude Code project directories with structured diagnostics, continuing discovery of valid sessions
  - Invalidate Cursor cached session data conservatively upon SQLite database or WAL modifications, reuse shared title formatting, and remove test-only storage aliases
  - Allow SQLite database discovery to retry gracefully when the database file is not yet initialized
- **Exports, sessions, and diagnostics**
  - Share a single read session snapshot across print, JSON, and Markdown exports within one request to prevent data drift from ongoing source changes
  - Bound memory usage during batch Markdown exports by releasing payloads after projection using a temporary lease
  - Invalidate cached session titles and facts upon session rename or metadata modification
  - Preserve diagnostic sinks through full session reads across query, collect, and URI workflows to capture recoverable warnings
  - Isolate optional summary generation failures in URI workflows so core session exports succeed
  - Centralize output path policies and map export directories uniformly across interactive, query, and URI modes
- **Configuration, i18n, and npm packaging**
  - Preserve valid values during legacy TOML recovery without silent drops, and distinguish parse errors from empty configurations
  - Derive search roots and storage locations dynamically from providers instead of hardcoded paths
  - Follow POSIX locale environment variable precedence (`LC_ALL` > `LC_MESSAGES` > `LANG`)
  - Classify missing binary errors in the npm wrapper by specific failure cause (unsupported platform, corrupted file, permissions), and optimize tarball staging and binary path resolution

### Performance

- Parse transcript text outside search index transactions to avoid blocking concurrent database access
- Bound Markdown batch export payload retention to active worker concurrency rather than accumulating entire session histories

### Changed

- Update development and build dependencies: bump `ty` to 0.0.74, `astro` to 7.2.7, `wrangler` to 4.126.0, and `@types/react-dom` to 19.2.5
- Remove test-only helpers and storage aliases from production modules

## [0.15.2] - 2026-08-24

### Added

- Add a Japanese product landing page with localized navigation, metadata, installation guidance, capabilities, and FAQ content

### Fixed

- **CLI and query correctness**
  - Accept short options written with `=`, reject invalid day ranges, non-positive or overflowing query limits, and explicitly empty formats, and warn when lower-priority explicit modes are ignored
  - Preserve quoted or escaped spaces in structured `path:` / `cwd:` values, keep collect query URIs attached to collect mode, and apply provider/session scope before the final global result limit
  - Preserve canonical Unicode case-insensitive matches and local calendar/timezone rules across supported platforms
- **Search-index consistency**
  - Index only provider-normalized session text, track every provider-owned change source with exact freshness signatures, and prevent narrow search windows from evicting wider indexed history
  - Remove stale searchable content when a refresh fails, expire sessions not observed for 30 days, and continue with structured diagnostics when individual sessions or FTS5 operations fail
- **Provider resilience**
  - Skip invalid UTF-8 JSONL records and incomplete active tails without hiding surrounding committed records, retry file-provider roots that appear later, and prevent direct lookup candidates from escaping their session root
  - Match Cursor request IDs literally, refresh provider metadata for each operation, normalize Kimi session identity and logical message counts, report incomplete OpenCode counts as unknown, and support older SQLite builds
- **Exports and configuration**
  - Enforce provider format support in URI and interactive workflows, reject ambiguous export outcomes, prevent filename collisions, and make raw copies and generated summaries atomic
  - Preserve TOML comments, whitespace, and field order during configuration edits; refuse lossy rewrites of legacy invalid TOML; hide redirected secret input; and retain owner-only permissions for private files and logging directories
- **Collect and diagnostics**
  - Isolate unreadable sessions and provider warnings so healthy work continues, redact remote error bodies, classify output failures, and report private diagnostic-log write failures
  - Scope diagnostic callbacks to the active operation, invalidate changed file-session caches, and refresh retained cache metadata instead of leaking stale facts between requests
- **npm, release, and web reliability**
  - Preserve npm scoped registries, authentication, proxy, and CA settings when obtaining native packages while retaining checksum verification and bounded extraction
  - Make release retries content-aware, validate every native binary, wheel, npm tarball, and existing release asset before publishing, and keep the release workflow read-only until asset creation
  - Avoid reporting failed clipboard writes as successful and replace the vulnerable landing-page icon toolchain

### Performance

- Bound pending file parsing, collect session reads, and summary requests so memory follows configured concurrency rather than total history
- Prefer the persistent search index, stream limited results with memory proportional to the limit, and reuse query match evidence
- Prune old Kimi metadata before transcript reads, batch Cursor bubble metadata access, and reuse OpenCode discovery facts
- Discover each provider once per operation and share one bounded scheduling mechanism across scanner, provider, search, and collect workflows

### Changed

- Split CLI, collect, provider transcript, configuration, diagnostics, export, and localization responsibilities into focused typed modules while preserving the public API and default CLI behavior
- Delegate native npm package retrieval to the user's npm client so standard registry configuration is honored consistently across npm, pnpm, Bun, and npx entry points
- Add `tomlkit` for preserving configuration documents and `tzlocal` for platform-aware local timezone discovery; update the reviewed Python and landing-page toolchains
- Centralize native target metadata and make repeated PyPI, npm, and GitHub release attempts skip only byte-identical artifacts

## [0.15.1] - 2026-08-16

### Fixed

- Declare the OpenCode raw export `total_cost` accumulator as a float so sessions without cost data report the same numeric type as sessions with costs

### Changed

- Refresh the reviewed PEP 517 build closure to `hatchling` 1.32.0 and move the pinned type checker to `ty` 0.0.70
- Move the CI and release workflows to `astral-sh/setup-uv` v10
- Move the landing page runtime to `astro` 7.2.1 and `motion` 13.1.0

## [0.15.0] - 2026-08-13

### Fixed

- **Security and output boundaries**
  - Keep every newly created JSON, raw, and Markdown export tree owner-only, including OpenCode and ZCode raw exports, without changing existing user-owned directories
  - Isolate every collect and URI-summary input, intermediate summary, retry preview, and aggregate in typed, attributable JSON envelopes under fixed system rules
  - Sanitize untrusted dynamic values at all terminal output sinks, including scanner, config, selector, maintenance, search, export, collect, and URI workflows
- **Search and query correctness**
  - Give provider fast paths, FTS5, and in-process fallbacks one literal matching model: normalized Query phrases, distinct AND-ed Search terms, cross-field matches, contiguous CJK, escaped Unicode, literal operator text, and stable limits
- **Provider and statistics resilience**
  - Reject non-finite, overflowing, and malformed external scalar or message values without losing valid sessions, and bound JSONL bad-record diagnostics to an exact total plus five samples
  - Preserve whether message counts are exact or unknown through list, head, and stats so incomplete discovery is never reported as a complete total
- **Collect reliability**
  - Bound successful and error LLM response bodies, classify oversized responses as permanent, retry only classified transport failures, and separate transport retries from parse-correction attempts
- **CLI behavior**
  - Keep `-p`/`-page-size` as an ignored compatibility option while removing the unreachable pagination input path

### Performance

- Bound completed Session payload caching and release bulk Search/Collect reads after projection, so memory follows the active worker window instead of total Session history
- Stop role-scoped queries after each Provider finds its stable top-limit evidence instead of parsing every remaining Session
- Keep file-backed `--head` reads O(1) by reusing bounded discovery facts instead of rereading complete transcripts

### Changed

- Normalize each CLI request once into a typed operation so Query, URI, defaults, validation, and workflow dispatch share one set of facts
- Use one reviewed, hashed PEP 517 dependency closure for local, CI, and release builds, and cancel superseded CI runs

## [0.14.0] - 2026-07-30

### Fixed

- **Security and local data privacy**
  - Isolate untrusted session content and intermediate summaries from collect and URI-summary instructions with typed JSON envelopes and fixed system rules
  - Sanitize the remaining dynamic terminal fields, including selector labels, diagnostics, provider warnings, collect errors, and generated report text
  - Create JSON, raw, Markdown, and collect outputs with owner-only file permissions without changing user-owned source files or existing output directories
- **Provider correctness and resilience**
  - Discover Cursor from its read-only global store without requiring unrelated workspace storage, filter old composers before aggregating bubbles, and interpret naive timestamps as UTC
  - Keep Codex and Claude Code sessions whose first JSONL record exceeds the bounded scan window
  - Skip malformed non-object JSONL records and invalid numeric fields without losing otherwise readable sessions
  - Accumulate Claude Code token totals correctly and report Kimi's actual working directory in exports
  - Preserve quoted dotted TOML table names and empty tables during configuration edits
- **npm installation reliability**
  - Bound registry and tarball downloads by size, idle time, and total time, including decompression limits
  - Install verified native binaries atomically and repair an existing binary when its checksum is invalid

### Performance

- Make search-index updates linear by deleting FTS rows through stable row IDs instead of scanning content rows per session
- Push safe result limits and stable ordering into SQLite so broad top-N searches do not materialize every match
- Cache each Claude Code project's full session index, including misses, and avoid collisions between equally named project directories
- Apply Cursor's day window before bubble aggregation so excluded history no longer dominates short-window scans

### Changed

- **npm package now requires Node.js 22 or newer** (was `>=18`). Node 18 and 20 are end-of-life
  upstream and were never exercised by CI, so the old range promised compatibility that nothing
  verified. CI now tests the npm wrapper on both the minimum supported LTS (22) and the release
  runtime (24).
- Verify native binaries, wheels, and packed npm artifacts before the first publish step
- Gate the Astro landing page's type check and production build in CI, and consume committed lockfiles without implicit re-resolution
- Centralize normalized transcript reads while preserving each renderer, query, search, and collect workflow's existing content policy

## [0.13.0] - 2026-07-27

### Fixed

- **CLI exit codes and export outcomes**
  - `--list` now exits `1` when no usable local provider data exists, so `agent-dump --list && ...` fails when there is nothing to list
  - Interactive and URI export paths share one outcome model: every attempt keeps its path and failure, and interactive export exits `1` when every requested output fails while still preserving partial-success results
  - CLI modes are normalized into one immutable command plan before format and URI validation
- **Security and local data hygiene**
  - Sanitize untrusted session text before terminal, Markdown, and filename output
  - Restrict permissions on tool-owned derived session files and directories (owner-only)
  - Keep configuration edits from dropping unknown top-level keys, sections, or nested tables
- **Search, query, and collect correctness**
  - Build FTS5 queries as literal terms (operator syntax such as `AND`/`NEAR`/`*` is not interpreted); surface index errors on stderr with a `--reindex` hint
  - Stop treating failed content extractions as successfully indexed
  - Carry role-match evidence through query filtering so `role:` snippets come only from allowed messages
  - Validate the collect LLM endpoint and retry only retryable request failures
- **Provider resilience and session facts**
  - Isolate provider failures across every session-fetch path so one broken source cannot abort the rest
  - Bound Cursor subagent expansion against reference cycles and limit per-session work during listing
  - Derive working directory, provider project, session source, and cache invalidation sources through one shared session-facts boundary
  - Parse naive ISO-8601 provider timestamps as UTC so session order and `-days` filtering stay consistent across machines

### Performance

- Memoize Kimi work-directory hashing and add a direct session-id lookup path
- Drop redundant full passes over session content in shared export and filtering paths
- Route JSON export through the request-scoped session cache
- Fix quadratic search-index builds and cap peak index memory

### Changed

- Finish localizing user-facing CLI text, diagnostics, and provider next-step hints for `en`/`zh`
- Centralize provider discovery, concurrent listing/lookup, ordering, and failure isolation in `AgentScanner`
- Drive URI path prefixes and identifier labels from registry registration data instead of shared hard-coded branches
- Extract collect summary-payload and progress/stats layers into focused modules
- Rebuild the product landing page with Astro (bilingual, version injected from the Python package) and improve Lighthouse scores

### Tests

- Add CLI end-to-end integration coverage and switchable English-locale path tests
- Expand regression coverage for security sanitization, FTS query construction, config document preservation, session facts, export outcomes, exit-code conventions, and time utilities

## [0.12.0] - 2026-07-18

### Added

- **Provider capability discovery**
  - Added `--providers` and its `--capabilities` alias to show registered URI schemes, supported export formats, keyword fast paths, and local search-root status without scanning sessions
- **Relative collect windows**
  - Added explicit `-days N` support to collect mode, with date precedence of `-since/-until`, then explicit `-days`, then the existing today-only default

### Fixed

- **Export and credential security**
  - Normalize untrusted session IDs to one filename component and reject JSON, raw, or Markdown export paths that escape the selected output directory
  - Keep API credentials only on same-origin redirects and warn when collect requests use a non-HTTPS base URL
  - Create and overwrite credential-bearing configuration files with owner-only permissions throughout the write operation
- **Provider resilience and message fidelity**
  - Isolate provider scan failures so one broken source no longer aborts discovery of healthy providers
  - Preserve repeated Kimi tool outputs in arrival order instead of replacing earlier records for the same tool call

### Performance

- Parse independent collect sessions and search-index inputs concurrently while preserving deterministic result order
- Cache parsed session data across indexing, query filtering, and collect, with concurrent-read coalescing and update-based invalidation

### Changed

- Centralized normalized message assembly across Codex, Claude Code, Pi, and Kimi while preserving provider-specific output contracts
- Split Codex patch parsing and message enrichment into focused internal modules
- Pinned the native packaging toolchain in the locked packaging dependency group used by local builds and release CI

### Tests

- Expanded shared provider contracts and regression coverage for export boundaries, credentials, filtering, URI summaries, localization, collect, search, and scanner fault isolation

## [0.11.2] - 2026-07-12

### Fixed

- **Configuration file safety and parsing**
  - Parse valid TOML configuration with `tomllib` (or `tomli` on Python 3.10), while retaining a fallback for legacy invalid files
  - Escape quotes, backslashes, and `#` characters when writing configuration values
  - Restrict the configuration file permissions to `0600` because it can contain an API key

- **Provider and export robustness**
  - Keep provider parse warnings on stderr so URI/session output remains safe to pipe into a file
  - Skip malformed OpenCode message and part rows during export instead of failing the whole session
  - Use honest timestamp fallbacks for Cursor sessions instead of making unknown timestamps look current
  - Retry OpenAI requests without the unsupported `enable_thinking` parameter when an endpoint rejects it
  - Skip failed collect session summaries while preserving successful results, and retry the final summary once

### Performance

- Resolve provider session URIs directly when storage supports it, avoiding broad historical scans
- Prune old JSONL files by modification time before parsing them
- Use indexed key ranges for Cursor SQLite queries and provider-owned keyword filtering for SQLite agents
- Key search index state by provider and session, with automatic rebuilding for the old schema
- Share file-backed provider scanning, filename lookup, mtime pruning, and parallel parsing through `FileSessionAgent`

### Changed

- Providers now declare unsupported URI export formats instead of the shared CLI hardcoding provider names
- Show a stderr progress hint when a first search needs to index at least 10 sessions
- Simplify workflow dependency injection to expose only real runtime seams and keep stable collaborators local

### Tests

- Expanded regression coverage for configuration parsing and permissions, provider lookup/export behavior, collect fault tolerance, search indexing, and CLI workflows

## [0.11.1] - 2026-06-25

### Fixed

- **Collect structured summary merging**
  - Parse the first JSON object from structured LLM responses so extra trailing text or objects do not invalidate an otherwise usable summary
  - Fall back to deterministic local payload merging when session-level or group-level LLM merge retries still return malformed JSON, instead of failing the full collect run
  - Cap OpenAI structured summary responses at 4096 tokens to reduce malformed merge output from overlong completions

### Diagnostics

- Log invalid structured response length, head preview, and tail preview to make collect parse failures easier to inspect

## [0.11.0] - 2026-06-23

### Added

- **ZCode provider support**
  - Added `ZCodeAgent` for ZCode SQLite sessions at the macOS and Windows default database paths
  - Added `zcode://<session_id>` URI support for direct printing, JSON/Markdown/raw export, list/interactive flows, query filters, search, stats, and collect
  - Added ZCode to the provider registry, path diagnostics, top-level public API exports, README, and skill recipes

- **Bilingual web landing pages**
  - Added build-time pre-rendering for English `/` and Simplified Chinese `/zh/` landing pages
  - Added localized metadata, `hreflang` alternates, structured data, sitemap entries, and an Open Graph image for the static landing page

### Changed

- **Release and web build flow**
  - Added `just build-web` and made web deployment rebuild the pre-rendered landing pages before deploying
  - Updated npm version-sync checks so committed landing pages must stay aligned with `web/i18n.mjs` and the Python version source

### Tests

- Added ZCode provider, contract, scanner, query, CLI, and public API regression coverage
- Added npm test coverage for package-version alignment and stale landing-page output

## [0.10.3] - 2026-06-14

### Changed

- **SQLite query performance**
  - Reused already-loaded Cursor bubble rows when resolving session request IDs, avoiding duplicate per-composer SQLite reads during session listing
  - Deleted search index FTS rows directly by session or agent instead of selecting row IDs and deleting each row one at a time

### Tests

- Added regression coverage for Cursor session listing query count
- Added regression coverage to keep search index cleanup to one FTS delete per table

## [0.10.2] - 2026-06-13

### Fixed

- **Collect structured summaries**
  - Retry invalid structured summary responses with parser feedback and an invalid-response preview instead of repeating the same prompt
  - Tighten collect summary prompts so JSON string values escape embedded double quotes or use Chinese quotation marks

### Tests

- Added regression coverage for malformed JSON summary responses with unescaped double quotes
- Pinned timezone-sensitive collect query tests to UTC so they remain stable across local date boundaries

## [0.10.1] - 2026-06-08

### Fixed

- **Collect event extraction**
  - Ignore tool-role messages and tool parts when building collect summaries so raw tool output does not dominate the summary context
  - Fall back to the provided session text when a session contains only tool events

## [0.10.0] - 2026-05-31

### Added

- **Pi provider support**
  - Added `PiAgent` for Earendil Pi JSONL sessions under `PI_HOME/agent/sessions`, `~/.pi/agent/sessions`, and `data/pi`
  - Added `pi://<session_id>` URI support for direct printing, JSON/Markdown/raw export, list/interactive flows, query filters, search, stats, and collect
  - Converted Pi message entries, tool calls, tool results, bash executions, compactions, branch summaries, custom messages, and image parts into the unified session schema
  - Preserved Pi tree metadata such as `entry_id`, `parent_id`, and `entry_type` in exported messages

### Changed

- **Provider registry and public API**
  - Registered Pi in the central provider registry and path diagnostics
  - Added `PiAgent` to the top-level public API exports and provider package exports
  - Updated README, AGENTS, and skill recipes with Pi paths, provider names, URI examples, and capability boundaries

### Tests

- Added Pi unit coverage for path discovery, availability checks, metadata parsing, entry conversion, and JSON export
- Extended provider contract, scanner, path, and public API regression tests to cover Pi

## [0.9.1] - 2026-05-24

### Changed

- **Collect tool output previews**
  - Compacted tool-call state and output previews in collect event text so AI summaries receive concise arguments, status, and output snippets instead of large raw payloads
  - Shortened common command-output wrappers in collect previews to reduce prompt noise while preserving useful execution context


### Fixed

- **OpenCode session export performance**
  - Batched OpenCode `part` queries by message ID to avoid repeated per-message database queries when exporting sessions with many messages

- **Provider-scoped URI lookup**
  - Scoped URI session lookup to the parsed provider name so matching session IDs in other providers cannot be returned for a provider-specific URI


## [0.9.0] - 2026-05-06

### Added

- **Collect dry-run preview**
  - Added `--dry-run` for `--collect` to complete scanning, query filtering, chunk planning, and save-path resolution while skipping AI calls and file writes
  - Preview output includes date range, provider breakdown, session/chunk counts, configured concurrency, and output path

- **Insight collect mode**
  - Added `--collect-mode insight` for author insight summaries using `scene`, `stuck`, and `turning` fields
  - Kept `pm` as the default collect mode for project-management summaries

- **Ranked search evidence**
  - `--search` now prints provider, updated time, URI, rank, and highlighted snippet evidence for each result
  - Search-backed query matching preserves ranking before applying a global `limit:`

- **Cursor public API export**
  - Added `CursorAgent` to the top-level `agent_dump.__all__` export surface
  - Added regression coverage to keep the documented public API importable

### Changed

- **Faster JSONL provider scanning**
  - Codex and Claude Code now use bounded head/tail JSONL metadata reads for listing and indexing
  - JSONL session parsing now runs concurrently across session files, reducing scan cost on large histories
  - Search index freshness checks now account for related source files such as Codex context and wire files

- **CLI workflow modules**
  - Extracted shared CLI behavior into `cli_shared.py`
  - Split session, URI, collect, stats, and reindex flows into dedicated workflow modules with focused tests

- **Documentation and web landing page**
  - Synced README, AGENTS, and skill recipes with the current multi-provider architecture
  - Added landing-page SEO metadata, structured data, robots.txt, and sitemap.xml

### Fixed

- **Provider source-missing diagnostics**
  - OpenCode and Cursor exports now report structured diagnostics when backing source files are unavailable
  - Added provider contract tests for missing source behavior and Cursor export boundaries

## [0.8.0] - 2026-04-19

### Added

- **Local full-text session search via SQLite FTS5**
  - `--search <keyword>`: full-text search across session titles, message content, reasoning, and tool state
  - `--reindex`: force rebuild of the full-text index
  - Dual tokenizer strategy: `unicode61` for Western text + `trigram` for CJK and substring matching
  - CJK preprocessing: inserts spaces between adjacent CJK characters so `unicode61` can tokenize them individually
  - Incremental updates based on source file modification time (mtime)
  - Graceful fallback to O(n) file scan when FTS5 is unavailable

- **Query filter integration**
  - Structured and scoped queries now leverage the search index when available
  - Falls back to file scan when index is stale or missing

### Changed

- **Build / test**
  - Added `tests/test_search_index.py` with comprehensive regression coverage
  - Updated `test_query_filter.py` for index-aware query behavior

## [0.7.0] - 2026-04-18

### Added

- **`--stats` session usage statistics**
  - Added `--stats` mode to show session usage statistics for the last N days
  - Dimensions include: total sessions, total messages (when available), grouped by agent, and grouped by time (Today, Yesterday, This Week, This Month, Earlier)
  - Supports `-days` parameter to adjust the statistics time range

- **Concurrent scanner**
  - Agent availability checks and session scanning are now concurrent, significantly reducing scan time in multi-agent scenarios
  - URI session lookup is also concurrent, reducing single-URI resolution latency

- **Kimi project path resolution**
  - Kimi agent now reads project info from `kimi.json` to resolve project hashes into real cwd paths
  - Improves path display and filtering accuracy for Kimi sessions in `--collect` and `--list`

### Improved

- **Test type safety**
  - Removed redundant `# type: ignore` comments in scanner concurrent tests

### Changed

- **Build environment upgrade**
  - Release pipeline Node.js upgraded to v24
  - npm package publishing now enables provenance for supply-chain trust

- **Development config**
  - Added `.worktree` to `.gitignore`

## [0.6.20] - 2026-04-12

### Added

- **Lightweight session metadata preview with `--head`**
  - Added a dedicated `--head` URI mode that prints lightweight session metadata without rendering full session content or exporting files
  - Added shared agent hooks and metadata extraction for fields such as model, message count, cwd/project, and subtargets
  - Added CLI validation and regression coverage for `--head` interactions with `--format` and `--summary`

- **Richer query capabilities across CLI and URI flows**
  - Added scoped `agents://<path>?q=<keyword>&providers=<names>` query URIs so path-constrained filtering works across list, interactive, and collect modes
  - Added structured query syntax with `provider:`, `role:`, `path:`, and `limit:` filters while keeping legacy query behavior compatible
  - Added coverage for scoped and structured query parsing and filtering

- **Configurable default output directory for JSON/raw exports**
  - Added `[export].output` in `config.toml` as the default output directory for JSON and raw exports
  - Output directory precedence is now `--output` > config > `./sessions`, while markdown keeps using `./sessions` unless explicitly overridden

### Changed

- **Session listing metadata is now extracted more directly**
  - Added lightweight summary-field extraction for session listings so CLI and selector views can show better metadata without fully loading sessions
  - Improved listing output for supported agents with fields such as message count and model when available

- **Session title fallback is now consistent across agents**
  - Extracted shared title normalization and fallback resolution into a dedicated module
  - Claude Code and Codex now follow the same explicit → message → directory fallback chain for more stable titles

- **Error diagnostics are now structured and actionable**
  - Replaced opaque failure lines with structured diagnostics that expose candidate search roots, failure reasons, and next-step guidance
  - Updated agents to report searchable roots so CLI errors can explain what was checked instead of only reporting failure

### Fixed

- **Invalid structured query errors are clearer**
  - Refined the invalid query message wording and included explicit next-step guidance in the CLI output

## [0.6.19] - 2026-04-10

### Added

- **CLI shortcut presets for common workflows**
  - Added shortcut preset expansion so common CLI workflows can be invoked with shorter preset-style inputs
  - Added config and CLI coverage for preset parsing and expansion behavior

### Changed

- **Collect progress reporting now includes workload overview**
  - Added a collect start summary that reports session count, chunk count, configured concurrency, and agent distribution before summary work begins
  - Refined progress output to be more readable and contextual during collect runs, including TTY spinner cleanup before overview printing

- **Query filter now avoids redundant session-data scans**
  - When the source file is already directly searchable, query filtering now skips the fallback session-data search path
  - Added regression coverage for the new query filter behavior

## [0.6.18] - 2026-04-05

### Fixed

- **Cursor empty-message placeholders removed**
  - Stop emitting synthetic `[empty message]` entries for Cursor assistant bubbles that contain only whitespace and no tool/plan/text payload
  - This fixes both JSON export and `--format print` output so Cursor sessions no longer contain placeholder messages that were never part of the original conversation

### Changed

- **Cursor subagent export now preserves event ordering**
  - Export Cursor subagent calls as their own tool events at the original parent-turn timestamp instead of folding everything into one merged record
  - Append the subagent's final visible assistant output as a later standalone message at its real completion timestamp, preserving interleaving with other parent-session turns
  - Record subagent `prompt`, `model`, `subagent_type`, and `subagent_id` when available, while continuing to omit the subagent's internal intermediate steps

## [0.6.17] - 2026-04-03

### Added

- **CLI version flag**
  - Added `-v` / `--version` so the CLI can print the current `agent-dump` version and exit immediately
  - Added CLI coverage for the new version output path

### Changed

- **Timestamp normalization and local-time display**
  - Normalize parsed session timestamps to UTC internally before any downstream formatting or comparison
  - Display session times in the user's local timezone in CLI listing and interactive selection flows
  - Added regression coverage for timezone-aware formatting across shared agent parsing and selector/CLI output

## [0.6.16] - 2026-04-02

### Fixed

- **JSON export now creates missing output directories**
  - Made `export_session()` create the target output directory for Claude Code, Codex, Kimi, and OpenCode exports before writing JSON
  - Fixed URI-mode JSON exports such as `agent-dump claude://... --format json --output <path>` failing when the target `<path>/<agent>` directory did not already exist
  - Added regression coverage for both agent-level exports and CLI URI exports targeting previously missing directories

## [0.6.15] - 2026-03-31

### Fixed

- **npm wrapper runtime binary recovery**
  - Made `@agent-dump/cli` recover the vendored native binary at runtime when `vendor/<target>/agent-dump` is missing, instead of assuming installation hooks already populated it
  - Fixed `bunx @agent-dump/cli` failures where Bun left the main package installed but did not provide the vendored binary before first run

### CI

- **Release binary staging validation**
  - Added a release-time validation step to fail publishing if staged npm platform binaries are missing, empty, or staged as text stubs instead of native executables

## [0.6.14] - 2026-03-31

### Fixed

- **Windows npm wrapper installation reliability**
  - Reworked `@agent-dump/cli` to install the matching native binary into the main package during `npm`/`npx` installation instead of relying on platform `optionalDependencies`
  - Fixed Windows `npx @agent-dump/cli` failures where `@agent-dump/cli-win32-x64/package.json` could not be resolved on real installs
  - Added checksum generation and verification for native npm binaries during release and install flows

## [0.6.13] - 2026-03-31

### Added

- **Agent registry for centralized agent metadata**
  - Introduced `AgentRegistration` dataclass and a single `AGENT_REGISTRATIONS` tuple as the source of truth for all agent names, factories, URI schemes, and help text
  - Replaced scattered agent setup logic in CLI with registry-based helpers (`create_registered_agents`, `get_uri_scheme_map`, etc.)

### Changed

- **Collect mode module decomposition**
  - Extracted LLM HTTP transport into `collect_llm` (OpenAI/Anthropic request functions)
  - Extracted shared data models and constants into `collect_models`
  - Extracted workflow orchestration into `collect_workflow` with explicit dependency injection via `CollectWorkflowDeps`
- **CLI and rendering module separation**
  - Extracted session rendering and export logic into `rendering` module
  - Extracted URI parsing and session lookup into `uri_support` module
  - Simplified `cli.py` by delegating to the new focused modules

## [0.6.12] - 2026-03-26

### Added

- **Collect diagnostic logging and timeout configuration**
  - Added append-only JSONL diagnostics for collect runs, with a default log path under the config directory
  - Added `summary_timeout_seconds` to collect config so LLM summary requests can be tuned without code changes
  - Added `[logging]` config support to enable/disable collect diagnostics and override the log file path

## [0.6.11] - 2026-03-23

### Added

- **Cursor agent support across CLI and scanner**
  - Added `cursor` as a first-class agent option in CLI workflows and session scanning
  - Added Cursor coverage in README usage docs
- **Cursor request-id URI retrieval**
  - Cursor sessions can now be loaded by request-id style identifiers in URI flows

### Changed

- **Cursor session parsing quality**
  - Improved session title formatting for better readability
  - Refined message extraction and ordering behavior in Cursor conversations
- **Web landing page presentation**
  - Updated UI copy, structure, and styling for clearer product communication

### Fixed

- **Cursor session availability and ordering**
  - Streamlined session availability checks to avoid false positives in listing/export paths
  - Improved message sorting consistency during Cursor session rendering/export

## [0.6.10] - 2026-03-23

### Added

- **Codex subagent export support**
  - Treat `spawn_agent` as a `subagent` tool in unified JSON export and attach returned `subagent_id` / `nickname`
  - Convert `<subagent_notification>...</subagent_notification>` user payloads into assistant messages with matching subagent metadata
  - Render Codex subagent calls and final outputs in `--format print` as `Assistant (nickname)` messages
  - Filter Codex `wait_agent` tool parts from JSON export only, without changing raw parsing or other formats

## [0.6.9] - 2026-03-22

### Added

- **Collect agent-specific deny filtering**
  - `--collect` now supports `[agent.<name>].deny` in `config.toml`
  - Sessions are ignored during collect when their `cwd`/project directory matches a deny path or is inside that path
  - Filtering is scoped to collect mode only and does not affect regular export, `--list`, `--interactive`, or URI flows

### Documentation

- Added collect config example for `[agent.claudecode].deny` and documented its collect-only scope

## [0.6.8] - 2026-03-16

### Added

- **Collect structured multi-stage reduction pipeline**
  - Rewrote collect summary from a simple "summarize each session then merge" approach into a full multi-stage pipeline: `scan_sessions → plan_chunks → summarize_chunks → merge_sessions → tree_reduction → render_final → write_output`
  - Uses a fixed JSON schema (10 structured fields: topics, decisions, key_actions, etc.) to generate summaries for each chunk
  - Aggregates all session summaries through tree reduction (GROUP_SIZE=8), layer by layer
  - Added `--save` option to specify the collect output path (directory or `.md` file)
  - Disabled thinking/reasoning for OpenAI and Anthropic requests to reduce unnecessary token overhead
  - stderr displays multi-stage progress events (scan_sessions, plan_chunks, summarize_chunks, etc.)

### Changed

- **Collect summary structure adjustment**
  - Session summaries now use structured JSON (10 fields) instead of free-text markdown
  - Output filename reverted to `agent-dump-collect-YYYYMMDD-YYYYMMDD.md` (customizable via `--save`)

### Improved

- Expanded test coverage for collect multi-stage progress and `--save` path resolution
- Improved test type safety using typed Session factories instead of mock objects

### Documentation

- Updated README/README_zh `--collect` description with multi-stage pipeline details and `--save` usage

### Dependencies

- Bump ruff 0.15.2 → 0.15.6, ty 0.0.18 → 0.0.23

### CI

- Added Cloudflare Pages deployment support and analytics tracking script (web landing page infrastructure, not visible to CLI users)

## [0.6.7] - 2026-03-10

### Changed

- **Collect summary pipeline**
  - `--collect` now summarizes each session first, then generates one final summary to avoid oversized prompts
  - Added configurable `[collect].summary_concurrency` for per-session summary fan-out
  - Shows session-summary progress from `0/N` on stderr during collect runs, with loading updates while AI requests are in flight
  - Writes collect reports as `agent-dump-collect-YYYYMMDD-YYYYMMDD.md`

## [0.6.6] - 2026-03-05

### Added

- **Collect summary mode**
  - Added `--collect` to gather session print content in a date range and summarize with AI
  - Added `-since/--since` and `-until/--until` date parameters (`YYYY-MM-DD` / `YYYYMMDD`)
  - Writes markdown report to terminal and `agent-dump-collect-YYYYMMDD.md` in current directory
- **Config management mode**
  - Added `--config view|edit` for AI config inspection and interactive editing
  - Added cross-platform config path resolution:
    - macOS/Linux: `~/.config/agent-dump/config.toml`
    - Windows: `%APPDATA%/agent-dump/config.toml`
  - Added config validation gates before running collect
- **URI summary mode**
  - Added `--summary` for URI mode AI summaries
  - Summary generation requires URI mode with `--format` including `json`
  - Falls back to warning-only behavior when config is missing/incomplete or AI requests fail

### Improved

- Expanded test coverage for collect date rules, collect output writing, config flow, and CLI mode dispatch

### Documentation

- Updated `skills/agent-dump/SKILL.md` and recipes with installation entrypoints and environment selection rules

### CI

- Staged native binaries in the release workflow

## [0.6.5] - 2026-03-03

### Added

- **Official agent data path discovery**
  - Supports `CODEX_HOME`, `CLAUDE_CONFIG_DIR`, and `KIMI_SHARE_DIR`
  - Uses `XDG_DATA_HOME` on Unix and `LOCALAPPDATA` / `APPDATA` on Windows for OpenCode data discovery
  - Keeps fallback to home directories and local `data/` fixtures for development
- **npm wrapper and standalone native binaries**
  - Adds `bunx @agent-dump/cli` and `npx @agent-dump/cli` as no-Python entry points
  - Publishes platform-specific binaries for macOS, Linux, and Windows

### Changed

- **Release versioning and distribution pipeline**
  - Moves package version metadata to `src/agent_dump/__about__.py` as the single source of truth
  - Validates version parity between Git tags and package metadata during release builds
  - Uses a unified GitHub release workflow for PyPI publishing and native binary delivery

### Improved

- Expanded regression coverage for path resolution, CLI path reporting, and version consistency
- Added smoke tests and PyInstaller packaging adjustments for packaged binary installs

## [0.6.4] - 2026-03-02

### Added

- **Kimi total token extraction from raw session files**
  - Exports `stats.total_tokens` from the last `_usage.token_count` entry in `context.jsonl`
  - Falls back to `wire.jsonl` when `context.jsonl` is unavailable
  - Keeps `total_input_tokens` and `total_output_tokens` extraction from wire usage records

## [0.6.3] - 2026-03-01

### Added

- **Multi-format export and raw session output**
  - `--format` now supports comma-separated values such as `json,markdown,raw`
  - Added `raw` export support for all agents
  - Keeps `md` as a compatibility alias for `markdown`
- **Codex plan export reconstruction**
  - Extracts assistant `<proposed_plan>` blocks as structured `plan` parts
  - Merges the following user approval or rejection into `approval_status` and `output`
  - Hides consumed approval messages from exported conversations to avoid duplication

### Changed

- **Mode-specific format behavior**
  - URI mode can combine `print` with file exports like `print,json`
  - Interactive mode supports `json`, `markdown`, and `raw`, but rejects `print`
- **Codex skill wrapper export behavior**
  - Converts `<skill><name>...</name></skill>` user wrapper messages into assistant `tool=skill` entries in JSON export
  - Keeps non-JSON session data unchanged so text rendering still preserves the original payload

### Improved

- Expanded Codex regression coverage for plan approval handling and skill export conversion

## [0.6.2] - 2026-02-28

### Fixed

- **Codex response export deduplication**
  - Exports visible assistant `reasoning` and `text` content only from `response_item`
  - Prevents duplicate assistant thinking/commentary caused by mirrored `event_msg` records

### Changed

- **Codex `apply_patch` tool export shape**
  - Normalizes `custom_tool_call(name=apply_patch)` as `tool=patch`
  - Rebuilds patch input into per-file operation blocks under `state.arguments.content`
  - Uses diff text for file edits, final file content for new files, and empty content for delete/pure-move operations
  - Keeps raw patch text for debugging and preserves tool output backfilling by `call_id`

## [0.6.1] - 2026-02-28

### Added

- **Kimi parser support for `context.jsonl` sessions**
  - Supports Kimi's newer session storage layout
  - Normalizes tool titles and skips noisy `SetTodoList` tool entries

### Fixed

- **Codex export reconstruction**
  - Corrected exported timestamps for reconstructed messages and tool calls
  - Improved assistant/tool grouping so tool calls no longer attach to reasoning-only messages
- **Claude Code tool trace export**
  - Cleans tool traces in exported conversations
  - Backfills missing tool outputs when reconstructing assistant state

### Improved

- Expanded regression coverage for Kimi, Codex, and Claude Code session parsing
- Added `.uv-cache/` to `.gitignore`

## [0.6.0] - 2026-02-26

### Breaking Changes

- **CLI option syntax update for filter/paging flags**
  - `--days` -> `-days` (short alias `-d`)
  - `--query` -> `-query` (short alias `-q`)
  - `--page-size` -> `-page-size` (short alias `-p`)
  - `--list`, `--interactive`, `--output` keep double-dash style

### Added

- **Internationalization support (English/Chinese)**
  - New `--lang {en,zh}` option to force CLI language
  - Introduced centralized translation module for user-facing messages
- **Export format selection via `--format`**
  - Supports `json`, `md`, and `print`
  - Adds Markdown export path for session output

### Changed

- **Format defaults by mode**
  - URI mode defaults to `print`
  - Interactive/export workflows default to `json`
- **Python compatibility baseline**
  - Adjusted code paths to support Python `>=3.10`

### Improved

- **CI automation**
  - Added GitHub Actions workflow to run lint, type check, and tests
  - Expanded CI Python matrix coverage (3.10-3.14)

### Documentation

- Updated README/README_zh with new CLI option syntax and format usage examples
- Added Skills integration docs and CLI recipes under `skills/agent-dump/`

## [0.5.0] - 2026-02-24

### Added

- **Query filtering (`--query`)** across agents
  - Supports both `keyword` and `agent1,agent2:keyword` formats
  - Supports agent alias `claude` -> `claudecode`
  - Adds keyword matching on session title/content for faster targeting
- **Codex URI variant support**: `codex://threads/<session_id>`
  - `codex://threads/<id>` and `codex://<id>` now resolve to the same session

### Changed

- **List mode output behavior** (`--list`)
  - Now prints all matched sessions in one pass (no pagination prompts)
  - `--page-size` remains accepted for backward compatibility but is ignored in list mode

### Fixed

- **Message filtering in exports and URI text rendering**
  - Filters `developer` role messages
  - Filters injected context-like user messages (e.g. AGENTS/instructions/environment blocks)
  - Reduces prompt/context noise in exported session data

### Improved

- **Test coverage**
  - Added comprehensive CLI tests (URI parsing, list behavior, message filtering)
  - Added targeted tests for query filtering and Codex export filtering

## [0.4.0] - 2026-02-23

### Added

- **URI Mode** - Direct session text dump via agent session URIs
  - New command: `agent-dump <uri>` (e.g., `opencode://session-id`)
  - Supported URI schemes: `opencode://`, `codex://`, `kimi://`, `claude://`
  - Renders formatted session text with message content directly to terminal
  - Useful for quick inspection of session content without exporting to file
- **Agent Session URI Display** - Show URIs in CLI list and interactive selector
  - Each session now displays its unique URI for easy reference
  - Copy-paste friendly format for URI mode usage
- **Development Command** - Added `just isok` to run lint, check, and test in one command

### Fixed

- **Session Listing Interrupt Handling** - Properly handle quit and interrupt signals
  - Returns boolean from `display_sessions_list` to indicate user quit intent
  - Handles `EOFError` and `KeyboardInterrupt` as quit signals

## [0.3.0] - 2026-02-23

### Breaking Changes

- **CLI default behavior changed**: Running `agent-dump` without arguments now shows help instead of entering interactive mode
  - Use `--interactive` flag to enter interactive selection mode
  - Use `--days N` without other flags to auto-activate list mode

### Added

- **Pagination support** for list mode (`--list`)
  - New `--page-size` parameter to control sessions per page (default: 20)
  - Interactive pagination with "Press Enter to see more, or 'q' to quit"
- **Time-based grouping** in interactive mode
  - Sessions grouped by: Today, Yesterday, This Week, This Month, Earlier
  - Visual separators between time groups for easier navigation
- **Large session warning**: Shows warning when more than 100 sessions are found, suggesting to use `--days` to narrow the range

### Fixed

- **`--days` filter now works correctly in `--list` mode**
  - Previously showed all scanned sessions regardless of time filter
  - Now properly filters sessions based on the specified time range
- **Timezone compatibility**: Fixed datetime comparison errors between offset-naive and offset-aware datetimes
  - Claude Code and Codex agents use UTC-aware datetimes
  - OpenCode and Kimi agents use naive datetimes
  - All comparisons now normalized to UTC

### Improved

- Interactive agent selection now shows filtered session counts based on `--days` parameter
- Better user experience with clear prompts and navigation instructions

## [0.2.0] - 2026-02-22

### Added

- Multi-agent support with extensible architecture
  - Added `BaseAgent` abstract class and `Session` data model
  - Implemented agents for OpenCode, Codex, Kimi, and Claude Code
  - Added `AgentScanner` to discover available agents and sessions
  - Refactored CLI to support agent selection and unified export format
- Smart session title extraction for Claude Code and Codex
  - Claude Code: Use `sessions-index.json` metadata for titles when available
  - Codex: Use global state `thread-titles` cache for titles when available
  - Both: Fall back to message extraction if metadata not found

### Changed

- Replaced `inquirer` with `questionary` for interactive selection
- Reorganized project structure with `agents/` directory
- Removed old `db.py` and `exporter.py` modules in favor of agent-based approach
- Updated tests to work with new architecture

### Improved

- Error handling across all agents with try-catch blocks and descriptive messages
- Standardized imports with UTC timezone handling
- Fixed key binding safety checks in selector module
- Improved title extraction for Claude Code's content list format
- Used consistent file opening mode across all agents

## [0.1.0] - 2025-02-21

### Added

- Initial release of agent-dump
- Support for OpenCode session export
- Interactive session selection with questionary
- Export sessions to JSON format
- Command-line interface with multiple options
  - `--days` - Filter sessions by recent days
  - `--agent` - Specify AI tool name
  - `--output` - Custom output directory
  - `--list` - List sessions without exporting
  - `--export` - Export specific session IDs
- Full session data export including messages, tool calls, and metadata
- Support for `uv tool install` and `uvx` execution

[0.15.9]: https://github.com/xingkaixin/agent-dump/releases/tag/v0.15.9
[0.15.8]: https://github.com/xingkaixin/agent-dump/releases/tag/v0.15.8
[0.15.7]: https://github.com/xingkaixin/agent-dump/releases/tag/v0.15.7
[0.15.6]: https://github.com/xingkaixin/agent-dump/releases/tag/v0.15.6
[0.15.5]: https://github.com/xingkaixin/agent-dump/releases/tag/v0.15.5
[0.15.4]: https://github.com/xingkaixin/agent-dump/releases/tag/v0.15.4
[0.15.3]: https://github.com/xingkaixin/agent-dump/releases/tag/v0.15.3
[0.15.2]: https://github.com/xingkaixin/agent-dump/releases/tag/v0.15.2
[0.15.1]: https://github.com/xingkaixin/agent-dump/releases/tag/v0.15.1
[0.15.0]: https://github.com/xingkaixin/agent-dump/releases/tag/v0.15.0
[0.14.0]: https://github.com/xingkaixin/agent-dump/releases/tag/v0.14.0
[0.13.0]: https://github.com/xingkaixin/agent-dump/releases/tag/v0.13.0
[0.12.0]: https://github.com/xingkaixin/agent-dump/releases/tag/v0.12.0
[0.11.2]: https://github.com/xingkaixin/agent-dump/releases/tag/v0.11.2
[0.11.1]: https://github.com/xingkaixin/agent-dump/releases/tag/v0.11.1
[0.11.0]: https://github.com/xingkaixin/agent-dump/releases/tag/v0.11.0
[0.10.3]: https://github.com/xingkaixin/agent-dump/releases/tag/v0.10.3
[0.10.2]: https://github.com/xingkaixin/agent-dump/releases/tag/v0.10.2
[0.10.1]: https://github.com/xingkaixin/agent-dump/releases/tag/v0.10.1
[0.10.0]: https://github.com/xingkaixin/agent-dump/releases/tag/v0.10.0
[0.9.1]: https://github.com/xingkaixin/agent-dump/releases/tag/v0.9.1
[0.9.0]: https://github.com/xingkaixin/agent-dump/releases/tag/v0.9.0
[0.8.0]: https://github.com/xingkaixin/agent-dump/releases/tag/v0.8.0
[0.7.0]: https://github.com/xingkaixin/agent-dump/releases/tag/v0.7.0
[0.6.16]: https://github.com/xingkaixin/agent-dump/releases/tag/v0.6.16
[0.6.13]: https://github.com/xingkaixin/agent-dump/releases/tag/v0.6.13
[0.6.12]: https://github.com/xingkaixin/agent-dump/releases/tag/v0.6.12
[0.6.10]: https://github.com/xingkaixin/agent-dump/releases/tag/v0.6.10
[0.6.11]: https://github.com/xingkaixin/agent-dump/releases/tag/v0.6.11
[0.6.8]: https://github.com/xingkaixin/agent-dump/releases/tag/v0.6.8
[0.6.9]: https://github.com/xingkaixin/agent-dump/releases/tag/v0.6.9
[0.6.7]: https://github.com/xingkaixin/agent-dump/releases/tag/v0.6.7
[0.6.6]: https://github.com/xingkaixin/agent-dump/releases/tag/v0.6.6
[0.6.5]: https://github.com/xingkaixin/agent-dump/releases/tag/v0.6.5
[0.6.4]: https://github.com/xingkaixin/agent-dump/releases/tag/v0.6.4
[0.6.3]: https://github.com/xingkaixin/agent-dump/releases/tag/v0.6.3
[0.6.2]: https://github.com/xingkaixin/agent-dump/releases/tag/v0.6.2
[0.6.1]: https://github.com/xingkaixin/agent-dump/releases/tag/v0.6.1
[0.6.0]: https://github.com/xingkaixin/agent-dump/releases/tag/v0.6.0
[0.5.0]: https://github.com/xingkaixin/agent-dump/releases/tag/v0.5.0
[0.4.0]: https://github.com/xingkaixin/agent-dump/releases/tag/v0.4.0
[0.3.0]: https://github.com/xingkaixin/agent-dump/releases/tag/v0.3.0
[0.2.0]: https://github.com/xingkaixin/agent-dump/releases/tag/v0.2.0
[0.1.0]: https://github.com/xingkaixin/agent-dump/releases/tag/v0.1.0

[1.0.0]: https://github.com/xingkaixin/agent-dump/releases/tag/v1.0.0
[1.1.0]: https://github.com/xingkaixin/agent-dump/releases/tag/v1.1.0
[1.1.1]: https://github.com/xingkaixin/agent-dump/releases/tag/v1.1.1
[1.2.0]: https://github.com/xingkaixin/agent-dump/releases/tag/v1.2.0
[1.2.1]: https://github.com/xingkaixin/agent-dump/releases/tag/v1.2.1
[1.2.2]: https://github.com/xingkaixin/agent-dump/releases/tag/v1.2.2
[1.2.3]: https://github.com/xingkaixin/agent-dump/releases/tag/v1.2.3
[1.2.4]: https://github.com/xingkaixin/agent-dump/releases/tag/v1.2.4
[1.2.5]: https://github.com/xingkaixin/agent-dump/releases/tag/v1.2.5
[1.2.6]: https://github.com/xingkaixin/agent-dump/releases/tag/v1.2.6
[1.2.7]: https://github.com/xingkaixin/agent-dump/releases/tag/v1.2.7
[1.2.8]: https://github.com/xingkaixin/agent-dump/releases/tag/v1.2.8
[1.2.9]: https://github.com/xingkaixin/agent-dump/releases/tag/v1.2.9
[1.2.10]: https://github.com/xingkaixin/agent-dump/releases/tag/v1.2.10
[1.2.11]: https://github.com/xingkaixin/agent-dump/releases/tag/v1.2.11
[1.2.12]: https://github.com/xingkaixin/agent-dump/releases/tag/v1.2.12
[1.2.13]: https://github.com/xingkaixin/agent-dump/releases/tag/v1.2.13
[1.2.14]: https://github.com/xingkaixin/agent-dump/releases/tag/v1.2.14
[1.3.0]: https://github.com/xingkaixin/agent-dump/releases/tag/v1.3.0
[1.3.1]: https://github.com/xingkaixin/agent-dump/releases/tag/v1.3.1
