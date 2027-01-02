export const LOCALES = ["en", "zh", "ja"] as const;
export type Locale = (typeof LOCALES)[number];

export const localeLabels = {
  en: "EN",
  zh: "中文",
  ja: "日本語",
} satisfies Record<Locale, string>;

export const site = {
  origin: "https://agent-dump.xingkaixin.me",
  paths: { en: "/", zh: "/zh/", ja: "/ja/" } as Record<Locale, string>,
  author: {
    name: "XingKaiXin",
    url: "https://xingkaixin.me/",
    github: "https://github.com/xingkaixin",
  },
  blogUrl: {
    en: "https://xingkaixin.me/en/",
    zh: "https://xingkaixin.me/",
    ja: "https://xingkaixin.me/en/",
  } as Record<Locale, string>,
  repo: "https://github.com/xingkaixin/agent-dump",
  codesesh: "https://codesesh.xingkaixin.me/",
  license: "https://github.com/xingkaixin/agent-dump/blob/main/LICENSE",
  downloadUrls: [
    "https://www.npmjs.com/package/@agent-dump/cli",
    "https://pypi.org/project/agent-dump/",
  ],
  npm: "https://www.npmjs.com/package/@agent-dump/cli",
  pypi: "https://pypi.org/project/agent-dump/",
  logo: "/assets/logo.png",
  ogImage: { path: "/assets/og-image.png", width: 1200, height: 631 },
  changelogUrl: {
    en: "https://github.com/xingkaixin/agent-dump/blob/main/CHANGELOG.md",
    zh: "https://github.com/xingkaixin/agent-dump/blob/main/docs/zh/CHANGELOG.md",
    ja: "https://github.com/xingkaixin/agent-dump/blob/main/CHANGELOG.md",
  } as Record<Locale, string>,
  skillCommand: "npx skills add xingkaixin/agent-dump",
};

// Session IDs are illustrative; schemes match the Provider registry.
export const providers = [
  { name: "Codex", example: "codex://threads/a1b2c3" },
  { name: "Claude Code", example: "claude://a1b2c3d4" },
  { name: "Qoder", example: "qoder://6f1e2d3c" },
  { name: "Qoder CN", example: "qoder-cn://9a8b7c6d" },
  { name: "ZCode", example: "zcode://sess-9f8e7d" },
  { name: "Kimi", example: "kimi://k-7a3f21" },
  { name: "Kimi-Code", example: "kimi-code://kc-4e9d12" },
  { name: "OpenCode", example: "opencode://5c4b3a" },
  { name: "Cursor", example: "cursor://req-8821" },
  { name: "Droid", example: "droid://5f3e2a1b-9c4d" },
  { name: "Grok", example: "grok://019b2c4f-7e1a" },
  { name: "Pi", example: "pi://019e7978-b2ec" },
  { name: "Pi Roam", example: "pi-roam://019e7978-b2ec" },
  { name: "oh-my-pi", example: "omp://019a0000-7000" },
  { name: "Gemini CLI", example: "gemini-cli://3f9a2c41" },
  { name: "DSH", example: "dsh://d5f0a2c1" },
  { name: "Dim", example: "dim://7acac3c1-d916" },
  { name: "DeepChat", example: "deepchat://session-123" },
  { name: "Cherry Studio", example: "cherry://topic-123" },
  { name: "MiniMax Code", example: "minimax://session-123" },
  { name: "Antigravity CLI", example: "antigravity-cli://agy-5d21f0" },
] as const;

export type UpdateItem = {
  version: string;
  date: string;
  title: string;
  description: string;
  command?: string;
  tags: string[];
};

type UiStrings = {
  htmlLang: string;
  ogLocale: string;
  dir: "ltr";
  title: string;
  description: string;
  softwareDescription: string;
  websiteDescription: string;
  keywords: string;
  ogImageAlt: string;
  skipLink: string;
  langLabel: string;
  darkThemeLabel: string;
  themeLight: string;
  themeDark: string;
  soundLabel: string;
  eyebrow: string;
  heroTitle: string;
  heroTitleAccent: string;
  heroDescription: string;
  ctaInstall: string;
  ctaSource: string;
  providersHeading: string;
  moreTools: { title: string; note: string };
  capabilitiesHeading: string;
  updatesHeading: string;
  viewFullChangelog: string;
  updates: UpdateItem[];
  installHeading: string;
  installNote: string;
  skillNote: string;
  copy: string;
  copied: string;
  faqHeading: string;
  faq: { question: string; answer: string }[];
  versionLabel: string;
  changelogLabel: string;
  footerTagline: string;
  footerGithub: string;
  footerBlog: string;
};

export const install = {
  nativeLabel: { en: "Native installation", zh: "原生安装", ja: "ネイティブインストール" },
  native: [
    {
      label: "curl",
      code: "curl -sSfL https://github.com/xingkaixin/agent-dump/releases/latest/download/install.sh | sh",
      note: {
        en: "macOS Intel / Apple Silicon · Linux x64 (glibc 2.17+). Installs to ~/.local/bin; run again to update.",
        zh: "macOS Intel / Apple Silicon · Linux x64（glibc 2.17+）。安装到 ~/.local/bin，再次运行即可更新。",
        ja: "macOS Intel / Apple Silicon・Linux x64（glibc 2.17以降）。~/.local/bin にインストール。再実行で更新できます。",
      },
    },
    {
      label: "Homebrew",
      code: "brew install xingkaixin/tap/agent-dump",
      note: {
        en: "macOS Intel / Apple Silicon · Linux x64. Update with brew upgrade agent-dump.",
        zh: "macOS Intel / Apple Silicon · Linux x64。通过 brew upgrade agent-dump 更新。",
        ja: "macOS Intel / Apple Silicon・Linux x64。brew upgrade agent-dump で更新できます。",
      },
    },
    {
      label: "Scoop",
      code: "scoop bucket add xingkaixin https://github.com/xingkaixin/scoop-bucket\nscoop install xingkaixin/agent-dump",
      note: {
        en: "Windows x64 with Scoop installed. Run in PowerShell; update with scoop update agent-dump.",
        zh: "Windows x64，需要已安装 Scoop。在 PowerShell 中运行，通过 scoop update agent-dump 更新。",
        ja: "Scoop を導入済みの Windows x64。PowerShell で実行し、scoop update agent-dump で更新できます。",
      },
    },
  ],
  globalLabel: { en: "Install globally", zh: "全局安装", ja: "グローバルにインストール" } as Record<
    Locale,
    string
  >,
  runLabel: { en: "Run without installing", zh: "免安装运行", ja: "インストールせずに実行" } as Record<
    Locale,
    string
  >,
  global: [
    { label: "uv", code: "uv tool install agent-dump" },
    { label: "npm", code: "npm install -g @agent-dump/cli" },
    { label: "pnpm", code: "pnpm add -g @agent-dump/cli" },
    { label: "bun", code: "bun add -g @agent-dump/cli" },
  ],
  run: [
    { label: "uvx", code: "uvx agent-dump --help" },
    { label: "npx", code: "npx @agent-dump/cli --help" },
    { label: "bunx", code: "bunx @agent-dump/cli --help" },
  ],
};

export const ui: Record<Locale, UiStrings> = {
  en: {
    htmlLang: "en",
    ogLocale: "en_US",
    dir: "ltr",
    title: "Export Codex, Claude Code & Cursor Sessions | Agent Dump",
    description:
      "Free local read-only CLI to export Codex, Claude Code, Cursor, Gemini CLI, and 15+ AI coding sessions to Markdown or JSON. Full-text search, no API key needed.",
    softwareDescription:
      "A local AI session CLI for individual developers and AI Agents. Search coding history, read conversations, export context with sources, and prepare reports.",
    websiteDescription: "Find, read, export, and reuse local AI coding sessions with Agent Dump.",
    keywords:
      "agent-dump, AI session export, Claude Code sessions, Codex sessions, ZCode sessions, Cursor sessions, Pi sessions, AI coding tool, session dump, CLI export, collect prompt, agent handoff, full-text search, developer tool",
    ogImageAlt: "Agent Dump: find, read, and export your AI coding conversations",
    skipLink: "Skip to content",
    langLabel: "Language",
    darkThemeLabel: "Dark theme",
    themeLight: "Light",
    themeDark: "Dark",
    soundLabel: "Sound effects",
    eyebrow: "Local AI session CLI",
    heroTitle: "Local AI sessions,",
    heroTitleAccent: "ready for your next Agent.",
    heroDescription:
      "Search, read, and export local sessions from Codex, Claude Code, Cursor, and more to Markdown or JSON with one URI syntax. Free, open source, local read-only, and never modifies source data.",
    ctaInstall: "Install",
    ctaSource: "GitHub",
    providersHeading: `${providers.length} tools, one URI grammar`,
    moreTools: { title: "More tools", note: "PRs welcome" },
    capabilitiesHeading: "What it does",
    updatesHeading: "What's New",
    viewFullChangelog: "View full changelog on GitHub",
    updates: [
      {
        version: "v1.3.1",
        date: "2026-12-26",
        title: "Pi Roam Support & End-to-End Speedups Across Discovery, Search, MCP, and Collect",
        description:
          "Read, search, and export Pi Roam main and subagent sessions (pi-roam://) alongside 19 other local AI coding tools, with read-only SQLite access and fork deduplication. Every hot path runs faster: zero-DOM streaming scans and per-session caching accelerate Cursor, OpenCode, Cherry Studio, DeepChat, MiniMax, and Pi Roam discovery and stats; FTS5 search pushes down role, limit, and facet filters; MCP keeps warm caches across requests; and CLI cursor reads, HTML export, browse TUI, and collect --emit-bundle handle large histories with less overhead.",
        command: "npx @agent-dump/cli@1.3.1 list -q 'provider:pi-roam'",
        tags: ["Pi Roam", "Performance", "MCP & Search"],
      },
      {
        version: "v1.3.0",
        date: "2026-12-21",
        title: "Token & Cost Stats, Offline HTML Export, Faster Discovery & Redesigned TUI",
        description:
          "Track recorded token usage and USD spend across Codex, Claude Code, Cursor, and other local AI coding sessions with agent-dump stats --group-by provider|model|day|week|month|session, backed by an incremental SQLite usage cache. Export any session or message excerpt to a standalone, zero-network HTML5 page with --format html --open for instant browser review. Cold discovery and FTS5 indexing get faster with a persistent metadata cache and streaming scanners, while the redesigned browse reader and config editor auto-detect light and dark terminals via OSC 11.",
        command: "npx @agent-dump/cli@1.3.0 stats --group-by model",
        tags: ["Token & Cost Stats", "HTML Export", "Performance"],
      },
      {
        version: "v1.2.14",
        date: "2026-12-11",
        title: "Local MCP Server, Structured Filters, Input Bundles & Obsidian-Ready Exports",
        description:
          "Connect any MCP-compatible AI Agent directly to your local Codex, Claude Code, Cursor, and other coding history over read-only stdio with agent-dump mcp. Filter sessions by touched file, model, tool errors, or subagents using file:, model:, has:error, has:subagent, and --here. Prepare deterministic pre-sliced collect input packs with --emit-bundle, export Obsidian-friendly Markdown with --frontmatter and --readable-names, and scan faster in browse with a top Filter Strip, compact tool summaries, and one-key cited copy (C).",
        command: "npx @agent-dump/cli@1.2.14 mcp",
        tags: ["MCP Server", "Structured Filters", "Markdown Export"],
      },
      {
        version: "v1.2.13",
        date: "2026-11-24",
        title: "Faster CLI Across Every Workflow, Lighter Binary, Japanese Guides",
        description:
          "Listing, searching, exporting, and summarizing Codex, Claude Code, Cursor, and other local AI sessions runs up to 2.4x faster, with up to 83% lower peak memory on large JSONL rollouts and a 21% smaller native binary. Exports stream directly to disk and full-text search indexes update in batched transactions. The website drops its client React bundle for faster page loads and adds Japanese export guides for Codex and Claude Code.",
        command: 'npx @agent-dump/cli@1.2.13 list --days 7',
        tags: ["Performance", "Session Export", "Full-Text Search"],
      },
      {
        version: "v1.2.12",
        date: "2026-11-20",
        title: "Filter Sessions by Date Range, Refresh the Reader In Place",
        description:
          "List, search, browse, and read Codex, Claude Code, Cursor, and other AI sessions within an exact local date range using --since and --until, so the next Agent handoff only reads the days you need. Every subcommand now has focused --help with examples, and conflicting flags are named in the error. The terminal session reader refreshes in place, copies message text, and switches Provider or lookback window without restarting. Multi-provider discovery runs in parallel, and full-text search uses the FTS5 index for more query types.",
        command: 'npx @agent-dump/cli@1.2.12 list --since 2026-11-01 --until 2026-11-07',
        tags: ["Date Range", "Session Reader", "Full-Text Search"],
      },
      {
        version: "v1.2.11",
        date: "2026-11-17",
        title: "Save and Verify Agent Handoffs",
        description:
          "Save a complete prompt handoff from Codex, Claude Code, Cursor, and other AI sessions directly to a file with --emit-prompt --output. Check the saved candidate manifest with --verify-manifest before the next Agent reads sessions, without API configuration or model calls. Handoff instructions clarify pagination and activity-date filtering. Codex session discovery and paginated reading do less copying, and AI collect reuses HTTP connections across summary stages.",
        command: 'npx @agent-dump/cli@1.2.11 collect --days 7 --emit-prompt --output ./prompt.txt',
        tags: ["Prompt Handoff", "AI Collect", "Performance"],
      },
      {
        version: "v1.2.10",
        date: "2026-11-15",
        title: "Antigravity ACP Sessions and Searchable Tool Errors",
        description:
          "Find and export Antigravity ACP sessions from T3 Code alongside regular Antigravity CLI history. Sessions with multiple workspaces now use the active project directory, and exports retain known tool results, explicit errors, and child session links. OpenCode, Kimi-Code, and DeepChat also preserve more tool evidence. Full-text search includes tool errors, so you can find failed commands and reuse their context in the next Agent handoff.",
        command: 'npx @agent-dump/cli@1.2.10 list -q "provider:antigravity-cli"',
        tags: ["Antigravity ACP", "Full-Text Search", "Session Export"],
      },
      {
        version: "v1.2.9",
        date: "2026-11-11",
        title: "Redesigned Session Reader and Faster AI Collect",
        description:
          "The terminal session reader groups Codex, Claude Code, Cursor, and other AI sessions by day, folds long runs of tool calls, and shows your position, search hits, and the keys you can press. Long sessions no longer stall the list. AI collect skips sessions last updated before the requested range, so weekly summaries read less. Codex plan replies are no longer lost in session export, and failed providers or invalid config now return a clear error instead of an empty result.",
        command: 'npx @agent-dump/cli@1.2.9 --browse',
        tags: ["Session Reader", "AI Collect", "Session Export"],
      },
      {
        version: "v1.2.8",
        date: "2026-11-06",
        title: "Faster Codex Session Export and Search",
        description:
          "Exporting or searching Codex sessions no longer scans every rollout to find subagents. With thousands of Codex sessions, this removes about 16 seconds from each export and full-text search. Only subagents the parent session actually starts or mentions are merged into its transcript, so background reviews no longer appear in the parent export.",
        command: 'npx @agent-dump/cli@1.2.8 export codex://SESSION_ID --format markdown',
        tags: ["Codex", "Session Export", "Performance"],
      },
      {
        version: "v1.2.7",
        date: "2026-11-03",
        title: "Faster AI Collect and Full-Text Search",
        description:
          "AI collect sends independent LLM requests concurrently, so summarizing long Codex, Claude Code, Cursor, and other AI sessions no longer leaves workers idle. Full-text search reads session bodies in parallel to locate matches faster. The website loads lighter fonts, and the docs now match the CLI contract.",
        command: 'npx @agent-dump/cli@1.2.7 --collect --days 7',
        tags: ["AI Collect", "Full-Text Search", "Performance"],
      },
      {
        version: "v1.2.6",
        date: "2026-10-21",
        title: "Safer HTTPS Connections for AI Collect",
        description:
          "AI collect summarizes Codex, Claude Code, Cursor, and other supported AI sessions over HTTPS with an updated certificate trust list. After eMudhra intermediate CA keys leaked, it no longer trusts the emSign ECC Root CA - G3. Session export, full-text search, and prompt handoff work as before and are now covered by stricter CLI contract tests.",
        command: 'npx @agent-dump/cli@1.2.6 --collect --days 7',
        tags: ["AI Collect", "HTTPS Security", "Certificate Trust"],
      },
      {
        version: "v1.2.5",
        date: "2026-10-17",
        title: "Read Sessions from 9 More AI Coding Tools",
        description:
          "Export, search, and summarize AI sessions from Gemini CLI, Grok, Droid, Qoder, Qoder CN, Kimi-Code, oh-my-pi, Antigravity CLI, and DSH alongside Codex, Claude Code, Cursor, and other supported tools. Claude Code subagents, archived Codex rollouts, Cursor subagent chats, and the active Pi branch are read more completely, and recent-session lists skip stale files to return faster.",
        command: 'npx @agent-dump/cli@1.2.5 providers',
        tags: ["New Providers", "Session Export", "Faster Listing"],
      },
      {
        version: "v1.2.4",
        date: "2026-10-15",
        title: "More Flexible AI Collect",
        description:
          "Summarize Codex, Claude Code, Cursor, and other supported AI sessions with configurable reasoning and vendor-specific request options. AI collect adapts rejected default parameters for OpenAI-compatible services and reads Anthropic text replies after thinking blocks. Explore the redesigned website and guides.",
        command: 'npx @agent-dump/cli@1.2.4 --collect --days 7',
        tags: ["AI Collect", "Reasoning Options", "Model Compatibility"],
      },
      {
        version: "v1.2.3",
        date: "2026-10-11",
        title: "More Reliable Session Search and Export",
        description:
          "Find recently updated AI sessions in the right order, preserve more Kimi conversation text, and read Codex plan approvals and token totals correctly. Full-text search handles more Unicode and tool-state matches. Export and AI collect protect all supported session sources, and truncated AI reports are reported as failures.",
        command: 'npx @agent-dump/cli@1.2.3 list',
        tags: ["Session Export", "Full-text Search", "Data Protection"],
      },
      {
        version: "v1.2.2",
        date: "2026-10-10",
        title: "Switch Large Sessions with Less Waiting",
        description:
          "Browse long AI sessions from Codex, Claude Code, Cursor, and other supported tools with more responsive session switching. The terminal reader avoids repeated work when locating search matches and combines queued navigation keys so it loads the session where your cursor stops.",
        command: 'npx @agent-dump/cli@1.2.2 browse',
        tags: ["Terminal Reader", "Large Sessions", "Session Navigation"],
      },
      {
        version: "v1.2.1",
        date: "2026-10-08",
        title: "Faster Session Search and Batch Export",
        description:
          "Search and export AI sessions from Codex, Claude Code, Cursor, Kimi, OpenCode, ZCode, Pi, and other supported tools with less repeated reading and copying. Full-text search ranks matches before loading transcript text, and batch exports write files in parallel. AI collect excludes text without reliable dates from date-filtered reports and prompt handoffs without marking those reports incomplete.",
        command: 'npx @agent-dump/cli@1.2.1 search "database lock"',
        tags: ["Full-text Search", "Batch Export", "Dated Reports"],
      },
      {
        version: "v1.2.0",
        date: "2026-10-06",
        title: "Search, Read, and Export Without Leaving the Terminal",
        description:
          "Search Codex, Claude Code, Cursor, Kimi, OpenCode, ZCode, Pi, and other supported AI sessions in one reader. Preview matching context, export excerpts with source locators, or mark sessions for batch export. New subcommands shorten common workflows, and AI collect assigns text to its actual activity date. Queries now match every word, and date windows use the latest session update by default; use --time-field created for creation dates.",
        command: 'npx @agent-dump/cli@1.2.0 browse --search "database lock" --format json,markdown',
        tags: ["Reader Search", "Excerpt Export", "Batch Export"],
      },
      {
        version: "v1.1.1",
        date: "2026-10-03",
        title: "Find Recent Work and Reuse Conversations with Sources",
        description:
          "Find recently active sessions from Codex, Claude Code, Cursor, Kimi, OpenCode, ZCode, Pi, and other supported tools. Give agents bounded reading pages and prompt handoff instructions, or export selected context with source locators. AI collect now processes all eligible conversation text through chunks and marks incomplete reports. Full-text search and terminal reading also avoid repeated work.",
        command: "npx @agent-dump/cli@1.1.1 --list --time-field updated --days 7 --json",
        tags: ["Recent Activity", "Agent Reading", "Cited Context"],
      },
      {
        version: "v1.1.0",
        date: "2026-09-30",
        title: "Browse Sessions and Read Search Results in Context",
        description:
          "Browse Codex, Claude Code, Cursor, Kimi, OpenCode, ZCode, Pi, and other supported AI sessions in your terminal. Search within a conversation, inspect tool details, and export the selected session. Full-text search can now return message locators for reading nearby context, while JSON query output lets scripts and agents use results directly. Source sessions remain read-only.",
        command: "npx @agent-dump/cli@1.1.0 --browse",
        tags: ["Session Reader", "Full-Text Search", "JSON Output"],
      },
      {
        version: "v1.0.0",
        date: "2026-09-25",
        title: "Native Rust CLI for AI Session Workflows",
        description:
          "v1.0.0 brings a native Rust CLI to AI session export, full-text search, AI collect, and prompt handoff for Codex, Claude Code, Cursor, and other supported tools. Keep your CLI workflows with improved startup and export performance. Install the same v1.0.0 with curl, Homebrew, or Scoop, without Python or Node.js. Python imports and python -m agent_dump are removed; API users can pin 0.15.9.",
        command: "npx @agent-dump/cli@1.0.0 --help",
        tags: ["Rust CLI", "Session Export", "Full-Text Search"],
      },
      {
        version: "v0.15.9",
        date: "2026-09-24",
        title: "Export and Search OpenCode 2.x Sessions",
        description:
          "Keep using AI session export, full-text search, and AI collect after upgrading to OpenCode 2.x. Save conversations as Markdown or JSON, access legacy-only sessions alongside newer ones, and select a custom or channel database with OPENCODE_DB. Session data stays unchanged.",
        command: 'agent-dump --list -days 30 -query "provider:opencode"',
        tags: ["OpenCode 2.x", "Session Export", "Full-Text Search"],
      },
      {
        version: "v0.15.8",
        date: "2026-09-21",
        title: "Export and Search MiniMax Code Sessions",
        description:
          "Bring your MiniMax Code CLI conversations, child tasks, and archived sessions into AI session export, full-text search, and AI collect workflows. Save Markdown or JSON without changing source data. Long installation commands now wrap on narrow screens for easier reading and copying.",
        command: 'agent-dump --list -days 30 -query "provider:minimax"',
        tags: ["MiniMax Code", "Session Export", "Full-Text Search"],
      },
      {
        version: "v0.15.7",
        date: "2026-09-19",
        title: "Export and Search DeepChat and Cherry Studio Sessions",
        description:
          "Bring saved DeepChat conversations and Cherry Studio 2.x chats and agent sessions into your AI session export, full-text search, and AI collect workflows. Export Markdown or JSON while keeping source data unchanged. New English and Chinese guides walk you through exporting Codex sessions.",
        command: 'agent-dump --list -days 30 -query "provider:deepchat,cherry"',
        tags: ["DeepChat", "Cherry Studio", "Codex Export Guides"],
      },
      {
        version: "v0.15.6",
        date: "2026-09-13",
        title: "More Reliable Collect and Up-to-Date Session Reads",
        description:
          "Keep more visible dialogue in AI collect summaries, apply query filters consistently, and see when unreadable sessions leave gaps. OpenCode and ZCode session reads and full-text search now refresh after database changes. The landing page also loads faster.",
        command: 'agent-dump --collect -days 7 -query "provider:codex path:. limit:20" --dry-run',
        tags: ["AI Collect", "Session Reliability", "Faster Loading"],
      },
      {
        version: "v0.15.5",
        date: "2026-09-05",
        title: "Resilient Collect, Provider Pre-Scoping & Visual Redesign",
        description:
          "Collect workflows now gracefully preserve partial session successes during batch failures and isolate unknown projects cleanly. Scope providers upfront before discovery to accelerate queries, paired with an all-new WebGL landing visual experience.",
        command: 'agent-dump --collect --query "provider:codex" --days 7',
        tags: ["Resilient Collect", "Provider Scoping", "Visual Redesign"],
      },
      {
        version: "v0.15.4",
        date: "2026-09-01",
        title: "External Agent Handoff & Visible Dialogue Summaries",
        description:
          "Generate self-contained prompts with safe read-only URI commands using --emit-prompt, allowing external AI agents to autonomously collect sessions and author reports without local API configuration. Session summarization now strictly filters for visible human/assistant dialogue.",
        command: "agent-dump --collect --emit-prompt --save ./reports/weekly.md",
        tags: ["Agent Handoff", "AI Collect", "Dialogue Filter"],
      },
      {
        version: "v0.15.0",
        date: "2026-08-18",
        title: "Full-Text Search & Unified Relevance Ranking",
        description:
          "Fast SQLite FTS5 full-text indexing with intelligent CJK boundary segmentation. Search titles, transcripts, and reasoning across all seven AI coding tools with unified corpus scoring and literal phrase matching.",
        command: 'agent-dump --search "auth timeout" --days 30',
        tags: ["Full-Text Search", "FTS5", "Multi-Provider"],
      },
    ],
    installHeading: "Install",
    installNote: "Install with curl, Homebrew, or Scoop without Python or Node.js. uv and JavaScript packages remain available; JavaScript wrappers require Node.js 22+.",
    skillNote: "Or add it as an agent skill",
    copy: "Copy",
    copied: "Copied",
    faqHeading: "FAQ",
    faq: [
      {
        question: "What is Agent Dump?",
        answer:
          "Agent Dump is a local session tool for individual developers and AI Agents. Use it to find previous work, browse or page through conversations, export context with sources, and summarize eligible user/assistant text. It reads saved sessions without modifying their source data.",
      },
      {
        question: "Which AI coding tools does Agent Dump support?",
        answer:
          `Agent Dump supports ${providers.map((provider) => provider.name).join(", ")}. Formats, storage versions, and readable content vary by tool. Run agent-dump --providers --json to inspect capabilities and source paths.`,
      },
      {
        question: "How do you install Agent Dump?",
        answer:
          "Use the curl installer or Homebrew on macOS and Linux x64, or Scoop on Windows x64. These install the native CLI without Python or Node.js. You can also install with uv or npm, or run directly with uvx, npx, or bunx. See the installation section for commands and platform requirements.",
      },
    ],
    versionLabel: "Version",
    changelogLabel: "Changelog",
    footerTagline: "Find, read, and reuse local AI coding sessions.",
    footerGithub: "GitHub",
    footerBlog: "Blog",
  },
  zh: {
    htmlLang: "zh-Hans",
    ogLocale: "zh_CN",
    dir: "ltr",
    title: "Codex、Claude Code、Cursor 会话导出与搜索 | Agent Dump",
    description: "免费开源、本地只读 CLI：将 Codex、Claude Code、Cursor、Gemini CLI 等 21 款 AI 编码工具的对话导出为 Markdown 或 JSON，支持全文搜索与上下文交接。",
    softwareDescription: "面向个人开发者与 AI Agent 的本地会话 CLI。查找编码历史、读取对话、导出带来源的上下文并生成汇总报告。",
    websiteDescription: "使用 Agent Dump 查找、读取、导出和复用本地 AI 编码会话。",
    keywords:
      "agent-dump, AI 会话导出, Claude Code 会话, Codex 会话, ZCode 会话, Cursor 会话, Pi 会话, AI 编码工具, 会话导出, CLI 工具, 会话收集, 外部 Agent 交接, 全文搜索, 开发者工具",
    ogImageAlt: "Agent Dump：搜索、阅读和导出 AI 编码对话",
    skipLink: "跳到正文",
    langLabel: "语言",
    darkThemeLabel: "深色主题",
    themeLight: "浅色",
    themeDark: "深色",
    soundLabel: "交互音效",
    eyebrow: "本地 AI 会话 CLI",
    heroTitle: "让本地 AI 对话，",
    heroTitleAccent: "随时接力给下一个 Agent。",
    heroDescription:
      "用一套统一 URI 检索、阅读 Codex、Claude Code、Cursor 等本地会话，导出为 Markdown / JSON 或直接交给下一个 Agent。免费开源、本地只读，不改动任何源数据。",
    ctaInstall: "安装",
    ctaSource: "GitHub",
    providersHeading: `${providers.length} 款工具，一套 URI 语法`,
    moreTools: { title: "更多工具", note: "欢迎 PR" },
    capabilitiesHeading: "它能做什么",
    updatesHeading: "最新动态",
    viewFullChangelog: "在 GitHub 查看完整更新日志",
    updates: [
      {
        version: "v1.3.1",
        date: "2026-12-26",
        title: "新增 Pi Roam 支持，发现、搜索、MCP、导出与 Collect 全链路提速",
        description:
          "新增 Pi Roam 主会话与子代理会话支持（pi-roam://），只读读取本地 SQLite 并自动去重 Fork 子代理，现已覆盖 20 款本地 AI 编程工具。全链路性能显著提升：零 DOM 流式扫描与按会话缓存加速 Cursor、OpenCode、Cherry Studio、DeepChat、MiniMax 与 Pi Roam 的发现和 stats 统计；FTS5 搜索下推 role、limit 与结构化筛选；MCP 服务跨请求复用缓存；游标分页读取、离线 HTML 导出、browse 阅读器与 collect --emit-bundle 在大历史下更流畅，collect 网络重试也更稳健。",
        command: "npx @agent-dump/cli@1.3.1 list -q 'provider:pi-roam'",
        tags: ["Pi Roam", "性能", "MCP 与搜索"],
      },
      {
        version: "v1.3.0",
        date: "2026-12-21",
        title: "Token 与费用统计、离线 HTML 导出、发现搜索提速与新版 TUI",
        description:
          "使用 agent-dump stats --group-by provider|model|day|week|month|session 按 Provider、模型、日期或会话统计 Codex、Claude Code、Cursor 等本地 AI 编程会话的已记录 Token 与费用，内置增量 SQLite 缓存。新增 --format html --open 导出无网络请求的独立 HTML5 页面并直接在浏览器预览。持久化元数据缓存、流式扫描与索引 v7 大幅加速发现与检索，新版 browse 阅读器与配置编辑器还支持通过 OSC 11 自动适配浅色/深色终端。",
        command: "npx @agent-dump/cli@1.3.0 stats --group-by model",
        tags: ["Token 与费用统计", "HTML 导出", "性能"],
      },
      {
        version: "v1.2.14",
        date: "2026-12-11",
        title: "内置本地 MCP 服务、结构化筛选、预切分输入包与 Obsidian 友好导出",
        description:
          "运行 agent-dump mcp 即可通过只读 stdio 将本地 Codex、Claude Code、Cursor 等编程会话接入任意 MCP 兼容 Agent。新增 file:、model:、has:error、has:subagent 结构化筛选与 --here 当前项目快捷过滤。用 collect --emit-bundle 生成确定性预切分输入包，用 --frontmatter 和 --readable-names 导出适配 Obsidian 的 Markdown；终端阅读器 browse 新增顶部筛选栏、单行工具摘要与 C 一键带引用复制。",
        command: "npx @agent-dump/cli@1.2.14 mcp",
        tags: ["MCP 服务", "结构化筛选", "Markdown 导出"],
      },
      {
        version: "v1.2.13",
        date: "2026-11-24",
        title: "全流程更快更省内存，原生二进制瘦身，新增日文指南",
        description:
          "列出、搜索、导出和汇总 Codex、Claude Code、Cursor 等本地 AI 会话最高提速 2.4 倍，大型 JSONL 会话峰值内存最高降低 83%，原生可执行文件缩小约 21%。导出改为直接流式写盘，全文搜索索引按批量事务更新。产品网站移除客户端 React 依赖以加快首屏加载，并新增 Codex 与 Claude Code 日文导出指南。",
        command: 'npx @agent-dump/cli@1.2.13 list --days 7',
        tags: ["性能", "会话导出", "全文搜索"],
      },
      {
        version: "v1.2.12",
        date: "2026-11-20",
        title: "按日期范围筛选会话，阅读器原地刷新",
        description:
          "用 --since 和 --until 按本地日期精确列出、搜索、浏览和分页读取 Codex、Claude Code、Cursor 等 AI 会话，交接给下一个 Agent 时只读需要的那几天。每个子命令都有聚焦的 --help 和示例，参数冲突时错误信息会指出具体参数。终端会话阅读器可以原地刷新、复制消息正文，并在不重启的情况下切换 Provider 和回溯天数。多 Provider 会话发现改为并行，全文搜索有更多查询走 FTS5 索引。",
        command: 'npx @agent-dump/cli@1.2.12 list --since 2026-11-01 --until 2026-11-07',
        tags: ["日期范围", "会话阅读器", "全文搜索"],
      },
      {
        version: "v1.2.11",
        date: "2026-11-17",
        title: "交接提示词直接落盘，读取前校验清单",
        description:
          "用 --emit-prompt --output 将 Codex、Claude Code、Cursor 等 AI 会话的完整交接提示词直接保存到文件，避免命令输出被截断。下一个 Agent 读取会话前，可用 --verify-manifest 校验候选清单，无需配置 API 或调用模型。交接指令明确分页续读和活动日期筛选规则。Codex 会话发现与分页读取减少重复复制，AI collect 在各摘要阶段复用 HTTP 连接。",
        command: 'npx @agent-dump/cli@1.2.11 collect --days 7 --emit-prompt --output ./prompt.txt',
        tags: ["提示词交接", "AI collect", "性能"],
      },
      {
        version: "v1.2.10",
        date: "2026-11-15",
        title: "读取 Antigravity ACP 会话，搜索工具错误",
        description:
          "T3 Code 中的 Antigravity ACP 会话，现在可以和常规 Antigravity CLI 历史一起查找、导出。多工作区会话使用活跃项目目录，导出保留已知工具结果、显式错误和子会话关联。OpenCode、Kimi-Code 和 DeepChat 也保留更多工具执行信息。全文搜索包含工具错误，方便找回失败的命令，并把上下文交给下一个 Agent。",
        command: 'npx @agent-dump/cli@1.2.10 list -q "provider:antigravity-cli"',
        tags: ["Antigravity ACP", "全文搜索", "会话导出"],
      },
      {
        version: "v1.2.9",
        date: "2026-11-11",
        title: "会话阅读器重新设计，AI collect 更快",
        description:
          "终端会话阅读器按天分组 Codex、Claude Code、Cursor 等 AI 会话，折叠连续的工具调用，并显示当前位置、搜索命中数和可用按键。长会话不再拖慢列表。AI collect 跳过在时间范围之前就停止更新的会话，生成周报时读取更少。Codex 会话导出不再丢失计划后的用户回复；Provider 读取失败或配置无效时，明确报错而不是返回空结果。",
        command: 'npx @agent-dump/cli@1.2.9 --browse',
        tags: ["会话阅读器", "AI Collect", "会话导出"],
      },
      {
        version: "v1.2.8",
        date: "2026-11-06",
        title: "Codex 会话导出与搜索更快",
        description:
          "导出或搜索 Codex 会话时，不再扫描所有 rollout 来查找子 Agent。Codex 会话数达到数千时，每次导出和全文搜索可省去约 16 秒。只有父会话实际启动或提到的子 Agent 才会合并进对话记录，后台审查不再出现在父会话导出中。",
        command: 'npx @agent-dump/cli@1.2.8 export codex://SESSION_ID --format markdown',
        tags: ["Codex", "会话导出", "性能"],
      },
      {
        version: "v1.2.7",
        date: "2026-11-03",
        title: "AI collect 与全文搜索更快",
        description:
          "AI collect 并发发送彼此独立的 LLM 请求，汇总 Codex、Claude Code、Cursor 等工具的长 AI 会话时不再让 worker 空闲。全文搜索并行读取会话正文，更快定位命中位置。网站字体更轻量，文档与 CLI 契约保持一致。",
        command: 'npx @agent-dump/cli@1.2.7 --collect --days 7',
        tags: ["AI collect", "全文搜索", "性能"],
      },
      {
        version: "v1.2.6",
        date: "2026-10-21",
        title: "AI collect 的 HTTPS 连接更安全",
        description:
          "汇总 Codex、Claude Code、Cursor 等工具的 AI 会话时，AI collect 使用更新后的 HTTPS 证书信任列表。eMudhra 中间 CA 私钥泄露后，不再信任 emSign ECC Root CA - G3。会话导出、全文搜索和 prompt handoff 的行为不变，并由更严格的 CLI 契约测试覆盖。",
        command: 'npx @agent-dump/cli@1.2.6 --collect --days 7',
        tags: ["AI collect", "HTTPS 安全", "证书信任"],
      },
      {
        version: "v1.2.5",
        date: "2026-10-17",
        title: "新增 9 款 AI 编程工具的会话读取",
        description:
          "除 Codex、Claude Code、Cursor 等工具外，现在还可以导出、搜索和汇总 Gemini CLI、Grok、Droid、Qoder、Qoder CN、Kimi-Code、oh-my-pi、Antigravity CLI 和 DSH 的 AI 会话。Claude Code 子代理、Codex 归档会话、Cursor 子代理对话和 Pi 当前分支的读取更完整；列出近期会话时跳过过期文件，结果返回更快。",
        command: 'npx @agent-dump/cli@1.2.5 providers',
        tags: ["新增工具", "会话导出", "更快列出"],
      },
      {
        version: "v1.2.4",
        date: "2026-10-15",
        title: "AI collect 支持更多模型配置",
        description:
          "汇总 Codex、Claude Code、Cursor 等工具的 AI 会话时，可配置推理模式和厂商专用请求参数。AI collect 会调整 OpenAI 兼容服务拒绝的默认参数，并正确读取 Anthropic 思考块之后的文本回复。新版网站让你浏览功能与使用指南。",
        command: 'npx @agent-dump/cli@1.2.4 --collect --days 7',
        tags: ["AI collect", "推理配置", "模型兼容"],
      },
      {
        version: "v1.2.3",
        date: "2026-10-11",
        title: "会话搜索与导出更可靠",
        description:
          "按更新时间查找最近活跃的 AI 会话，完整读取 Kimi 文本，正确呈现 Codex 计划确认与 token 总量。全文搜索修复 Unicode 和工具状态匹配；导出与 AI collect 保护所有受支持的会话数据源，并将被截断的 AI 报告明确报告为失败。",
        command: 'npx @agent-dump/cli@1.2.3 list',
        tags: ["会话导出", "全文搜索", "数据保护"],
      },
      {
        version: "v1.2.2",
        date: "2026-10-10",
        title: "大型会话切换减少等待",
        description:
          "在终端浏览 Codex、Claude Code、Cursor 等工具的长篇 AI 会话时，切换响应更及时。阅读器减少定位搜索命中时的重复计算，并合并排队的连续导航按键，只加载光标最终停留的会话。",
        command: 'npx @agent-dump/cli@1.2.2 browse',
        tags: ["终端阅读器", "大型会话", "会话切换"],
      },
      {
        version: "v1.2.1",
        date: "2026-10-08",
        title: "搜索与批量导出减少等待",
        description:
          "搜索和导出 Codex、Claude Code、Cursor、Kimi、OpenCode、ZCode、Pi 等工具的 AI 会话时，减少重复读取和复制。全文搜索先排序再加载正文，批量导出并行写入文件。AI collect 在按日期筛选的报告和提示词交接中排除没有可靠日期的正文，不再因此将报告标记为不完整。",
        command: 'npx @agent-dump/cli@1.2.1 search "database lock"',
        tags: ["全文搜索", "批量导出", "按日期汇总"],
      },
      {
        version: "v1.2.0",
        date: "2026-10-06",
        title: "在终端完成搜索、阅读与批量导出",
        description:
          "在同一阅读器中搜索 Codex、Claude Code、Cursor、Kimi、OpenCode、ZCode、Pi 等工具的 AI 会话，预览命中上下文，导出带来源定位符的片段，或标记多个会话批量导出。新增子命令简化常用操作，AI collect 按正文的实际活动日期生成报告。查询现在要求每个词都匹配，日期筛选默认按会话最近更新时间；按创建时间筛选可用 --time-field created。",
        command: 'npx @agent-dump/cli@1.2.0 browse --search "database lock" --format json,markdown',
        tags: ["阅读器搜索", "片段导出", "批量导出"],
      },
      {
        version: "v1.1.1",
        date: "2026-10-03",
        title: "查找最近活跃会话，保留来源复用对话",
        description:
          "查找 Codex、Claude Code、Cursor、Kimi、OpenCode、ZCode、Pi 等工具最近活跃的会话，让 Agent 按页读取并接收提示词交接说明，或导出带来源定位符的上下文片段。AI collect 通过分块处理全部符合条件的对话正文，并标记不完整报告。全文搜索与终端阅读也减少了重复处理。",
        command: "npx @agent-dump/cli@1.1.1 --list --time-field updated --days 7 --json",
        tags: ["最近活动", "Agent 读取", "来源引用"],
      },
      {
        version: "v1.1.0",
        date: "2026-09-30",
        title: "终端浏览会话，定位搜索结果的上下文",
        description:
          "在终端浏览 Codex、Claude Code、Cursor、Kimi、OpenCode、ZCode、Pi 等工具的 AI 会话，搜索对话正文、查看工具详情并导出选中的会话。全文搜索可返回消息定位符，直接读取命中位置附近的上下文；JSON 查询输出让脚本和 Agent 直接使用结果。源会话保持只读。",
        command: "npx @agent-dump/cli@1.1.0 --browse",
        tags: ["会话阅读器", "全文搜索", "JSON 输出"],
      },
      {
        version: "v1.0.0",
        date: "2026-09-25",
        title: "原生 Rust CLI：会话工作流迈入 v1.0.0",
        description:
          "v1.0.0 使用原生 Rust CLI，保留 Codex、Claude Code、Cursor 等工具的 AI 会话导出、全文搜索、AI collect 和提示词交接，改善启动与导出性能。现有 v1.0.0 也可通过 curl、Homebrew 或 Scoop 安装，无需 Python 或 Node.js。Python 导入 API 和 python -m agent_dump 已移除；旧 API 使用方可固定 0.15.9。",
        command: "npx @agent-dump/cli@1.0.0 --help",
        tags: ["Rust CLI", "会话导出", "全文搜索"],
      },
      {
        version: "v0.15.9",
        date: "2026-09-24",
        title: "导出与搜索 OpenCode 2.x 会话",
        description:
          "升级到 OpenCode 2.x 后，继续使用 AI 会话导出、全文搜索和 AI collect。可将对话保存为 Markdown 或 JSON，同时读取新版会话与旧版独有会话，并通过 OPENCODE_DB 选择自定义或 channel 数据库。源会话数据保持不变。",
        command: 'agent-dump --list -days 30 -query "provider:opencode"',
        tags: ["OpenCode 2.x", "会话导出", "全文搜索"],
      },
      {
        version: "v0.15.8",
        date: "2026-09-21",
        title: "导出与搜索 MiniMax Code 会话",
        description:
          "MiniMax Code CLI 的可见对话、子任务与归档会话现已支持统一导出、全文搜索和 AI collect。可保存为 Markdown 或 JSON，源数据保持不变。落地页的长安装命令在窄屏下自动换行，方便阅读与复制。",
        command: 'agent-dump --list -days 30 -query "provider:minimax"',
        tags: ["MiniMax Code", "会话导出", "全文搜索"],
      },
      {
        version: "v0.15.7",
        date: "2026-09-19",
        title: "导出与搜索 DeepChat、Cherry Studio 会话",
        description:
          "DeepChat 已保存对话、Cherry Studio 2.x 普通聊天与 Agent 会话现已支持统一导出、全文搜索和 AI collect。可导出为 Markdown 或 JSON，源数据保持不变。新增中英文 Codex 导出教程，从查找会话到保存文件逐步说明。",
        command: 'agent-dump --list -days 30 -query "provider:deepchat,cherry"',
        tags: ["DeepChat", "Cherry Studio", "Codex 导出教程"],
      },
      {
        version: "v0.15.6",
        date: "2026-09-13",
        title: "会话收集更可靠，读取与搜索及时更新",
        description:
          "AI collect 在预算内保留更多可见对话，一致应用查询筛选，并明确报告无法读取的会话。OpenCode 与 ZCode 数据库变化后，会话读取和全文搜索会刷新缓存内容。落地页加载也得到改善。",
        command: 'agent-dump --collect -days 7 -query "provider:codex path:. limit:20" --dry-run',
        tags: ["AI 会话收集", "会话可靠性", "加载优化"],
      },
      {
        version: "v0.15.5",
        date: "2026-09-05",
        title: "会话收集容错保留、Provider 预剪裁与全新落地页视效",
        description:
          "批量会话收集全面支持部分失败保留，单会话读取异常不再中断全局任务，未识别项目独立安全归组；按 Provider 查询时提前剪裁扫描范围。落地页全新重塑，带来多层会话聚合与激光检索视效。",
        command: 'agent-dump --collect --query "provider:codex" --days 7',
        tags: ["Collect 容错", "Provider 剪裁", "视效升级"],
      },
      {
        version: "v0.15.4",
        date: "2026-09-01",
        title: "外部 Agent 提示词交接与纯净对话提取",
        description:
          "新增 --emit-prompt 选项，输出自包含的外部 Agent 提示词与只读 URI 指令，无需配置本地 API Key 即可交由外部 AI 独立完成会话收集与报告编写。会话摘要精准过滤工具执行与推理轨迹，仅保留用户与助手对话正文。",
        command: "agent-dump --collect --emit-prompt --save ./reports/weekly.md",
        tags: ["外部 Agent 交接", "AI 收集", "纯净对话提取"],
      },
      {
        version: "v0.15.0",
        date: "2026-08-18",
        title: "本地全文搜索与跨 Provider 统一检索",
        description:
          "内置 SQLite FTS5 全文搜索与中英文智能分词，支持跨七款 AI 编码工具秒级检索标题、正文对话与推理过程，提供全局一致的相关度打分与精确字面量匹配。",
        command: 'agent-dump --search "auth timeout" --days 30',
        tags: ["全文搜索", "FTS5", "多 Provider 检索"],
      },
    ],
    installHeading: "安装",
    installNote: "curl、Homebrew 和 Scoop 安装无需 Python 或 Node.js。也可继续使用 uv 或 JavaScript 包；JavaScript 包装器需要 Node.js 22+。",
    skillNote: "或作为 agent skill 添加",
    copy: "复制",
    copied: "已复制",
    faqHeading: "常见问题",
    faq: [
      {
        question: "Agent Dump 是什么？",
        answer:
          "Agent Dump 是面向个人开发者与 AI Agent 的本地会话工具。可查找历史工作、浏览或分页读取对话、导出带来源的上下文，以及汇总符合规则的 user/assistant 正文。读取已保存的会话，不修改源数据。",
      },
      {
        question: "Agent Dump 支持哪些 AI 编码工具？",
        answer:
          `Agent Dump 支持 ${providers.map((provider) => provider.name).join("、")}。各工具支持的格式、存储版本和内容范围有所不同。运行 agent-dump --providers --json 可检查能力与来源路径。`,
      },
      {
        question: "如何安装 Agent Dump？",
        answer:
          "macOS 和 Linux x64 可通过 curl 或 Homebrew 安装，Windows x64 可通过 Scoop 安装，均无需 Python 或 Node.js。也可继续使用 uv 或 npm 安装，或通过 uvx、npx、bunx 直接运行。具体命令和平台要求见安装区域。",
      },
    ],
    versionLabel: "版本",
    changelogLabel: "更新日志",
    footerTagline: "查找、读取和复用本地 AI 编码会话。",
    footerGithub: "GitHub",
    footerBlog: "博客",
  },
  ja: {
    htmlLang: "ja",
    ogLocale: "ja_JP",
    dir: "ltr",
    title: "Codex・Claude Codeの会話をエクスポート | Agent Dump",
    description: "CodexやClaude Codeの対話をMarkdown・JSONにエクスポート。ローカルのAI履歴を検索し、文脈を再利用できる無料のオープンソースCLI。21種類のツールに対応し、元の記録は変更しません。",
    softwareDescription: "個人開発者と AI Agent のためのローカルセッション CLI。履歴の検索、対話の閲覧、出典付きの文脈のエクスポート、レポート作成に対応します。",
    websiteDescription: "Agent Dump でローカルの AI コーディング履歴を検索・閲覧・エクスポートして再利用。",
    keywords:
      "agent-dump, AIセッションのエクスポート, Claude Codeセッション, Codexセッション, ZCodeセッション, Cursorセッション, Piセッション, AIコーディングツール, セッション出力, CLIツール, プロンプト生成, 全文検索, 開発者ツール",
    ogImageAlt: "Agent Dump：AIコーディングの対話を検索・閲覧・エクスポート",
    skipLink: "本文へ移動",
    langLabel: "言語",
    darkThemeLabel: "ダークテーマ",
    themeLight: "ライト",
    themeDark: "ダーク",
    soundLabel: "効果音",
    eyebrow: "ローカル AI セッション CLI",
    heroTitle: "ローカルの AI 対話を、",
    heroTitleAccent: "次の Agent の文脈へ。",
    heroDescription:
      "Codex・Claude Code・Cursor などのローカルセッションをひとつの URI で検索・閲覧し、Markdown / JSON へエクスポート。無料のオープンソース、ローカル読み取り専用で元データは変更しません。",
    ctaInstall: "インストール",
    ctaSource: "GitHub",
    providersHeading: `${providers.length} のツール、1 つの URI 構文`,
    moreTools: { title: "その他のツール", note: "PRを歓迎します" },
    capabilitiesHeading: "できること",
    updatesHeading: "最新情報",
    viewFullChangelog: "GitHubで完全な変更履歴を表示",
    updates: [
      {
        version: "v1.3.1",
        date: "2026-12-26",
        title: "Pi Roam 対応と、検出・検索・MCP・エクスポート・Collect の全面高速化",
        description:
          "ローカル SQLite を読み取り専用で扱う Pi Roam のメインおよびサブエージェントセッション（pi-roam://）に対応し、対応ツールは 20 種類になりました。主要パスも全面的に高速化：ゼロ DOM ストリーミング走査とセッション単位キャッシュで Cursor・OpenCode・Cherry Studio・DeepChat・MiniMax・Pi Roam の検出と stats 集計を短縮し、FTS5 検索のフィルター下押し、MCP サーバーのキャッシュ永続化、CLI カーソル読み取りキャッシュ、HTML 出力・browse TUI・collect --emit-bundle の処理効率とネットワーク再試行を改善しました。",
        command: "npx @agent-dump/cli@1.3.1 list -q 'provider:pi-roam'",
        tags: ["Pi Roam", "パフォーマンス", "MCP・検索"],
      },
      {
        version: "v1.3.0",
        date: "2026-12-21",
        title: "トークン・コスト集計、オフライン HTML 出力、高速な検出と刷新された TUI",
        description:
          "agent-dump stats --group-by provider|model|day|week|month|session で、Codex・Claude Code・Cursor などローカル AI セッションの記録済みトークン数とコストをプロバイダー・モデル・期間別に集計し、SQLite キャッシュで高速に再計算できます。--format html --open で外部通信なしの単一 HTML5 ページを書き出してブラウザですぐ確認可能。永続メタデータキャッシュとストリーミング走査で検出と検索を高速化し、刷新した browse リーダーと設定エディターは OSC 11 で明暗テーマを自動判定します。",
        command: "npx @agent-dump/cli@1.3.0 stats --group-by model",
        tags: ["トークン・コスト統計", "HTML 出力", "パフォーマンス"],
      },
      {
        version: "v1.2.14",
        date: "2026-12-11",
        title: "ローカル MCP サーバー、構造化フィルター、入力バンドルと Obsidian 対応エクスポート",
        description:
          "agent-dump mcp により、Codex・Claude Code・Cursor などのローカル履歴をそのまま読み取り専用 stdio で MCP 対応 Agent に接続できます。file:・model:・has:error・has:subagent と --here でプロジェクトやエラー別に絞り込み、collect --emit-bundle で日付分割済みの入力パックを生成可能。--frontmatter と --readable-names で Obsidian 向けの Markdown を出力でき、browse リーダーにもフィルターバー、1 行ツール要約、出典付きコピー（C）を追加しました。",
        command: "npx @agent-dump/cli@1.2.14 mcp",
        tags: ["MCP サーバー", "構造化フィルター", "Markdown 出力"],
      },
      {
        version: "v1.2.13",
        date: "2026-11-24",
        title: "全ワークフローを高速化・省メモリ化、日本語エクスポートガイドを追加",
        description:
          "Codex、Claude Code、Cursor などのローカル AI セッションの一覧表示・全文検索・エクスポート・要約が最大 2.4 倍高速になり、大きな JSONL セッションのピークメモリを最大 83% 削減、ネイティブバイナリも約 21% 軽量化しました。エクスポートは直接ストリーミング書き込みになり、全文検索インデックスの更新も一括トランザクション化されています。公式サイトはクライアント側の React バンドルを廃止して表示を高速化し、Codex と Claude Code の日本語ガイドを追加しました。",
        command: 'npx @agent-dump/cli@1.2.13 list --days 7',
        tags: ["パフォーマンス", "セッションエクスポート", "全文検索"],
      },
      {
        version: "v1.2.12",
        date: "2026-11-20",
        title: "日付範囲でセッションを絞り込み、リーダーをその場で更新",
        description:
          "--since と --until で、Codex、Claude Code、Cursor などの AI セッションをローカル日付の範囲で一覧・検索・閲覧・ページ読み込みできます。次の Agent への引き継ぎでは必要な日だけを読めます。すべてのサブコマンドに例付きの専用 --help が付き、フラグが競合するとエラーで該当フラグを示します。ターミナルのセッションリーダーは再起動せずにその場で更新し、メッセージ本文をコピーし、Provider や遡る日数を切り替えられます。複数 Provider のセッション検出は並列化され、全文検索はより多くのクエリで FTS5 インデックスを使います。",
        command: 'npx @agent-dump/cli@1.2.12 list --since 2026-11-01 --until 2026-11-07',
        tags: ["日付範囲", "セッションリーダー", "全文検索"],
      },
      {
        version: "v1.2.11",
        date: "2026-11-17",
        title: "引き継ぎプロンプトを保存し、候補一覧を検証",
        description:
          "Codex、Claude Code、Cursor などの AI セッションから作る引き継ぎプロンプトを、--emit-prompt --output でファイルへ直接保存し、コマンド出力の切り捨てを防げます。次の Agent がセッションを読む前に、--verify-manifest で候補一覧を検証できます。API 設定やモデル呼び出しは不要です。引き継ぎ指示ではページ送りと活動日による絞り込みを明確にしました。Codex のセッション検出とページ読み込みのコピーを減らし、AI collect は要約の各段階で HTTP 接続を再利用します。",
        command: 'npx @agent-dump/cli@1.2.11 collect --days 7 --emit-prompt --output ./prompt.txt',
        tags: ["プロンプト引き継ぎ", "AI collect", "パフォーマンス"],
      },
      {
        version: "v1.2.10",
        date: "2026-11-15",
        title: "Antigravity ACP セッションとツールエラー検索",
        description:
          "T3 Code の Antigravity ACP セッションを、通常の Antigravity CLI 履歴と一緒に検索・エクスポートできます。複数のワークスペースがあるセッションはアクティブなプロジェクトディレクトリを使い、既知のツール結果、明示的なエラー、子セッションへのリンクを保持します。OpenCode、Kimi-Code、DeepChat のツール実行情報も改善しました。全文検索にはツールエラーも含まれるため、失敗したコマンドを見つけ、そのコンテキストを次の Agent に引き継げます。",
        command: 'npx @agent-dump/cli@1.2.10 list -q "provider:antigravity-cli"',
        tags: ["Antigravity ACP", "全文検索", "セッションエクスポート"],
      },
      {
        version: "v1.2.9",
        date: "2026-11-11",
        title: "セッションリーダーを刷新し、AI collect を高速化",
        description:
          "ターミナルのセッションリーダーは Codex、Claude Code、Cursor などの AI セッションを日付ごとにまとめ、連続するツール呼び出しを折りたたみ、現在位置・検索ヒット数・使えるキーを表示します。長いセッションでも一覧が止まらなくなりました。AI collect は指定期間より前に更新が止まったセッションを読み込まないため、週次サマリーの読み込み量が減ります。Codex のセッションエクスポートでプラン後のユーザー返信が失われなくなり、プロバイダーの読み込み失敗や無効な設定は空の結果ではなく明確なエラーになります。",
        command: 'npx @agent-dump/cli@1.2.9 --browse',
        tags: ["セッションリーダー", "AI Collect", "セッションエクスポート"],
      },
      {
        version: "v1.2.8",
        date: "2026-11-06",
        title: "Codex セッションのエクスポートと検索を高速化",
        description:
          "Codex セッションをエクスポートまたは検索する際、サブエージェントを探すためにすべての rollout を走査しなくなりました。Codex セッションが数千件ある環境では、エクスポートと全文検索のたびに約 16 秒短縮されます。親セッションが実際に起動または参照したサブエージェントだけを会話記録に統合するため、バックグラウンドのレビューは親セッションのエクスポートに表示されなくなりました。",
        command: 'npx @agent-dump/cli@1.2.8 export codex://SESSION_ID --format markdown',
        tags: ["Codex", "セッションエクスポート", "パフォーマンス"],
      },
      {
        version: "v1.2.7",
        date: "2026-11-03",
        title: "AI collect と全文検索を高速化",
        description:
          "AI collect は互いに独立した LLM リクエストを並行して送信し、Codex、Claude Code、Cursor などの長い AI セッションを要約する際にワーカーが待機しなくなりました。全文検索はセッション本文を並列に読み込み、一致箇所をより速く特定します。Web サイトのフォントは軽量化し、ドキュメントは CLI の契約と一致させました。",
        command: 'npx @agent-dump/cli@1.2.7 --collect --days 7',
        tags: ["AI collect", "全文検索", "パフォーマンス"],
      },
      {
        version: "v1.2.6",
        date: "2026-10-21",
        title: "AI collect の HTTPS 通信をより安全に",
        description:
          "Codex、Claude Code、Cursor などの AI セッションを要約する AI collect は、更新した HTTPS 証明書の信頼リストを使います。eMudhra の中間 CA 秘密鍵の漏洩を受け、emSign ECC Root CA - G3 を信頼しなくなりました。セッションのエクスポート、全文検索、prompt handoff の動作は変わらず、より厳密な CLI 契約テストで検証しています。",
        command: 'npx @agent-dump/cli@1.2.6 --collect --days 7',
        tags: ["AI collect", "HTTPS セキュリティ", "証明書の信頼"],
      },
      {
        version: "v1.2.5",
        date: "2026-10-17",
        title: "新たに 9 つの AI コーディングツールに対応",
        description:
          "Codex、Claude Code、Cursor などに加え、Gemini CLI、Grok、Droid、Qoder、Qoder CN、Kimi-Code、oh-my-pi、Antigravity CLI、DSH の AI セッションをエクスポート・検索・要約できます。Claude Code のサブエージェント、Codex のアーカイブ済みセッション、Cursor のサブエージェント会話、Pi のアクティブブランチをより完全に読み取り、最近のセッション一覧は古いファイルを読み飛ばして素早く表示します。",
        command: 'npx @agent-dump/cli@1.2.5 providers',
        tags: ["新規ツール", "セッション出力", "高速な一覧表示"],
      },
      {
        version: "v1.2.4",
        date: "2026-10-15",
        title: "AI collect のモデル設定を柔軟に",
        description:
          "Codex、Claude Code、Cursor などの AI セッションを、推論モードやサービス固有のリクエスト設定で要約できます。AI collect は OpenAI 互換サービスが拒否した既定のパラメーターを調整し、Anthropic の思考ブロック後のテキストを読み取ります。刷新したサイトで機能とガイドを確認できます。",
        command: 'npx @agent-dump/cli@1.2.4 --collect --days 7',
        tags: ["AI collect", "推論設定", "モデル互換性"],
      },
      {
        version: "v1.2.3",
        date: "2026-10-11",
        title: "セッション検索とエクスポートの信頼性を改善",
        description:
          "更新順で最近の AI セッションを探し、Kimi のテキストや Codex の計画承認・トークン集計を正しく読み取れます。全文検索の Unicode とツール状態の検索を修正。エクスポートと AI collect は対応する全セッションソースを保護し、途中で切れた AI レポートを失敗として通知します。",
        command: 'npx @agent-dump/cli@1.2.3 list',
        tags: ["セッション出力", "全文検索", "データ保護"],
      },
      {
        version: "v1.2.2",
        date: "2026-10-10",
        title: "長いセッションの切り替えを快適に",
        description:
          "Codex、Claude Code、Cursor などの長い AI セッションをターミナルで閲覧する際、切り替えの応答性を改善しました。検索位置の特定に伴う重複処理を減らし、連続した移動キーをまとめて、カーソルが止まったセッションを読み込みます。",
        command: 'npx @agent-dump/cli@1.2.2 browse',
        tags: ["ターミナルリーダー", "長いセッション", "セッション切り替え"],
      },
      {
        version: "v1.2.1",
        date: "2026-10-08",
        title: "セッション検索と一括エクスポートを高速化",
        description:
          "Codex、Claude Code、Cursor、Kimi、OpenCode、ZCode、Pi などの AI セッションの検索とエクスポートで、重複した読み取りやコピーを削減。全文検索は一致結果を並べ替えてから本文を読み込み、一括エクスポートはファイルを並列に書き出します。AI collect は日付で絞ったレポートと引き継ぎ用プロンプトから日時不明の本文を除外し、それだけでレポートを不完全と表示しなくなりました。",
        command: 'npx @agent-dump/cli@1.2.1 search "database lock"',
        tags: ["全文検索", "一括エクスポート", "日付別レポート"],
      },
      {
        version: "v1.2.0",
        date: "2026-10-06",
        title: "検索から閲覧、一括エクスポートまでターミナルで",
        description:
          "Codex、Claude Code、Cursor、Kimi、OpenCode、ZCode、Pi などの AI セッションを同じリーダーで検索。ヒット周辺の文脈を確認し、出典の位置情報付きで抜粋を保存したり、複数のセッションを選んで一括エクスポートできます。新しいサブコマンドで操作が短くなり、AI collect は本文の実際の活動日ごとにレポートを作成します。クエリはすべての単語に一致する方式に変わり、期間指定は更新日時が既定になります。作成日時で絞るには --time-field created を指定してください。",
        command: 'npx @agent-dump/cli@1.2.0 browse --search "database lock" --format json,markdown',
        tags: ["リーダー内検索", "抜粋の保存", "一括エクスポート"],
      },
      {
        version: "v1.1.1",
        date: "2026-10-03",
        title: "最近の作業を見つけ、出典付きで会話を再利用",
        description:
          "Codex、Claude Code、Cursor、Kimi、OpenCode、ZCode、Pi などで最近更新されたセッションを検索。エージェントにはページ単位の読み取りと引き継ぎ手順を渡し、必要な文脈は出典の位置情報付きでエクスポートできます。AI collect は対象となる会話本文を分割してすべて処理し、不完全なレポートを明示します。全文検索とターミナル閲覧の重複処理も削減しました。",
        command: "npx @agent-dump/cli@1.1.1 --list --time-field updated --days 7 --json",
        tags: ["最近の活動", "エージェントの読み取り", "出典付きの文脈"],
      },
      {
        version: "v1.1.0",
        date: "2026-09-30",
        title: "ターミナルでセッションを閲覧し、検索結果の文脈を読む",
        description:
          "Codex、Claude Code、Cursor、Kimi、OpenCode、ZCode、Pi などの AI セッションをターミナルで閲覧。会話内を検索し、ツールの詳細を確認して、選択したセッションをエクスポートできます。全文検索で得たメッセージの位置から前後の文脈を読み、JSON クエリ出力をスクリプトやエージェントで直接利用できます。元のセッションは読み取り専用です。",
        command: "npx @agent-dump/cli@1.1.0 --browse",
        tags: ["セッション閲覧", "全文検索", "JSON 出力"],
      },
      {
        version: "v1.0.0",
        date: "2026-09-25",
        title: "AI セッションのワークフローをネイティブ Rust CLI で",
        description:
          "v1.0.0 はネイティブ Rust CLI に移行。Codex、Claude Code、Cursor などの AI セッションエクスポート、全文検索、AI collect、プロンプト引き継ぎを維持し、起動とエクスポートの性能を改善します。同じ v1.0.0 を curl・Homebrew・Scoop で導入でき、Python や Node.js は不要です。Python API と python -m agent_dump は削除されるため、旧 API が必要な場合は 0.15.9 に固定できます。",
        command: "npx @agent-dump/cli@1.0.0 --help",
        tags: ["Rust CLI", "セッションエクスポート", "全文検索"],
      },
      {
        version: "v0.15.9",
        date: "2026-09-24",
        title: "OpenCode 2.x のセッションをエクスポート・検索",
        description:
          "OpenCode 2.x へのアップグレード後も、AIセッションのエクスポート、全文検索、AI collect を利用できます。対話を Markdown や JSON に保存し、新しいセッションと旧形式にのみ残るセッションをまとめて参照。OPENCODE_DB でカスタム・チャネル別データベースを選択でき、元のセッションデータは変更しません。",
        command: 'agent-dump --list -days 30 -query "provider:opencode"',
        tags: ["OpenCode 2.x", "セッションエクスポート", "全文検索"],
      },
      {
        version: "v0.15.8",
        date: "2026-09-21",
        title: "MiniMax Code のセッションをエクスポート・検索",
        description:
          "MiniMax Code CLI の表示可能な対話、子タスク、アーカイブ済みセッションで、AIセッションのエクスポート、全文検索、AI collect が利用可能に。元データを変更せず Markdown や JSON に保存できます。長いインストールコマンドは狭い画面でも折り返され、読み取りやコピーがしやすくなりました。",
        command: 'agent-dump --list -days 30 -query "provider:minimax"',
        tags: ["MiniMax Code", "セッションエクスポート", "全文検索"],
      },
      {
        version: "v0.15.7",
        date: "2026-09-19",
        title: "DeepChat・Cherry Studio のセッションをエクスポート・検索",
        description:
          "DeepChat の保存済み対話と Cherry Studio 2.x のチャット・エージェントセッションで、AIセッションのエクスポート、全文検索、AI collect が利用可能に。元データを変更せず Markdown や JSON に保存できます。Codex のセッションをエクスポートする手順を解説した英語・中国語ガイドも追加しました。",
        command: 'agent-dump --list -days 30 -query "provider:deepchat,cherry"',
        tags: ["DeepChat", "Cherry Studio", "Codex エクスポートガイド"],
      },
      {
        version: "v0.15.6",
        date: "2026-09-13",
        title: "より確実なセッション収集と最新データの読み取り",
        description:
          "AI collect は文字数の上限内で対話を保持し、検索条件を一貫して適用。読み取れないセッションも明示します。OpenCode と ZCode のデータベース更新後は、セッション読み取りと全文検索のキャッシュを更新。ランディングページの読み込みも改善しました。",
        command: 'agent-dump --collect -days 7 -query "provider:codex path:. limit:20" --dry-run',
        tags: ["AIセッション収集", "セッションの信頼性", "読み込み改善"],
      },
      {
        version: "v0.15.5",
        date: "2026-09-05",
        title: "セッション収集のエラー耐性強化とProvider事前絞り込み",
        description:
          "セッション一括収集時に一部の取得失敗があっても成功分を確実に保持し、未知プロジェクトを安全に分離。Provider指定時のスキャン範囲を事前剪定して高速化。製品ランディングページのデザインとビジュアルも全面刷新。",
        command: 'agent-dump --collect --query "provider:codex" --days 7',
        tags: ["収集エラー耐性", "Provider絞り込み", "デザイン刷新"],
      },
      {
        version: "v0.15.4",
        date: "2026-09-01",
        title: "外部Agentへのプロンプト引き継ぎと対話抽出",
        description:
          "--emit-prompt により、API設定なしで外部AIエージェントにセッション収集とレポート作成を委譲できるプロンプトを生成可能に。セッション要約時に対話本文のみを正確に抽出し、ノイズを排除します。",
        command: "agent-dump --collect --emit-prompt --save ./reports/weekly.md",
        tags: ["Agent引き継ぎ", "AI要約", "対話抽出"],
      },
      {
        version: "v0.15.0",
        date: "2026-08-18",
        title: "ローカル全文検索とプロバイダー横断スコアリング",
        description:
          "SQLite FTS5による高速な全文検索を搭載。7つのAIツールのタイトル、対話、推論履歴を横断して瞬時に検索し、一貫したスコアで関連セッションを見つけ出せます。",
        command: 'agent-dump --search "auth timeout" --days 30',
        tags: ["全文検索", "FTS5", "マルチプロバイダー"],
      },
    ],
    installHeading: "インストール",
    installNote:
      "curl、Homebrew、Scoop なら Python や Node.js は不要です。uv と JavaScript パッケージも利用できます。JavaScript ラッパーには Node.js 22 以降が必要です。",
    skillNote: "または agent skill として追加",
    copy: "コピー",
    copied: "コピーしました",
    faqHeading: "よくある質問",
    faq: [
      {
        question: "Agent Dumpとは何ですか？",
        answer:
          "Agent Dump は、個人開発者と AI Agent のためのローカルセッションツールです。過去の作業を検索し、対話を閲覧またはページ単位で読み取り、出典付きの文脈をエクスポートし、対象の user/assistant 本文を要約できます。保存済みのセッションを読み取り、元データは変更しません。",
      },
      {
        question: "Agent DumpはどのAIコーディングツールに対応していますか？",
        answer:
          `Agent Dump は ${providers.map((provider) => provider.name).join("、")} に対応しています。形式、ストレージのバージョン、読み取れる内容はツールによって異なります。agent-dump --providers --json で機能と読み取り元のパスを確認できます。`,
      },
      {
        question: "Agent Dumpをインストールするには？",
        answer:
          "macOS と Linux x64 では curl または Homebrew、Windows x64 では Scoop でインストールできます。Python や Node.js は不要です。uv や npm によるインストール、uvx・npx・bunx による直接実行も利用できます。コマンドと対応環境はインストール欄をご覧ください。",
      },
    ],
    versionLabel: "バージョン",
    changelogLabel: "変更履歴",
    footerTagline: "ローカルの AI コーディング履歴を検索・閲覧・再利用。",
    footerGithub: "GitHub",
    footerBlog: "ブログ",
  },
};
