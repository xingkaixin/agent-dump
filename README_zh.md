![logo](https://raw.githubusercontent.com/xingkaixin/agent-dump/refs/heads/main/assets/logo.png)

# Agent Dump

面向个人开发者与 AI Agent 的本地 AI 会话工具。查找、读取、导出和复用 21 款已支持编码工具的历史对话，严格只读，不修改会话源数据。

[使用说明](https://agent-dump.xingkaixin.me/zh/guides/)：导出 Codex 或 Claude Code 会话、搜索历史决策、交接 Agent 上下文、生成工作报告，以及保存到 Obsidian。 · [English README](README.md)

## 快速开始

[安装 CLI](#安装) 后，按任务选择入口。需要本机已有[支持工具](#支持的-ai-工具)保存的会话历史。完整路径发现顺序与各 Provider 读取规则见 [Provider 路径发现与读取规则](docs/providers/README.md#中文)。

### 个人开发者

```bash
# 浏览当前项目最近一周活跃的会话
agent-dump browse --here --days 7

# 筛选涉及某个文件或出现工具报错的会话
agent-dump list --here -q 'file:auth.rs has:error' --days 30
agent-dump search 'auth timeout' --here --days 30

# 导出为带 YAML frontmatter 和可读文件名的 Markdown（适合 Obsidian / 知识库）
agent-dump export codex://SESSION_ID --format markdown --frontmatter --readable-names --output ./sessions
```

将 `codex://SESSION_ID` 替换为 `list` 或 `search` 结果中的真实 URI。查询默认按更新时间筛选；需要按创建时间筛选时加 `--time-field created`。不传 URI 运行 `agent-dump export` 可进入交互式批量选择导出。

### AI Agent

```bash
# 检查支持格式与本地路径，再查找候选会话
agent-dump providers --json
agent-dump list --here --days 7 --json

# 查看轻量元数据，再分页读取正文（或生成按需读取提示词）
agent-dump head codex://SESSION_ID --json
agent-dump read codex://SESSION_ID --order asc --limit 20 --json
agent-dump read-prompt codex://SESSION_ID

# 生成确定性、已按日期切分的 collect 输入包交给外部 Agent（无需 API 配置）
agent-dump collect --days 7 --emit-bundle --output ./bundle --save ./reports/weekly.md --json

# 或直接通过本地只读 stdio MCP 接入
agent-dump mcp
```

务必检查退出码与 `status`（`ok` / `partial`），不能将 `partial` 当作完整读取。`read` 需按游标续读直到顶层 `has_more=false` 且 `data.next_cursor=null`。`--emit-bundle` 和 `--emit-prompt` 仅准备任务输入，不生成最终报告。详见[本地 stdio MCP 服务器](#本地-stdio-mcp-服务器)、[机器可读输出](#机器可读输出)、[消息定位与上下文](#消息定位与上下文)和 [SKILL.md](skills/agent-dump/SKILL.md)。

## 支持的 AI 工具

运行 `agent-dump providers --json` 可检查本机实际检测到的路径和导出格式。完整路径优先级、平台默认目录与底层读取规则见 [docs/providers/README.md](docs/providers/README.md#中文)。

| Provider | URI 协议 | 环境变量覆盖 / 默认路径 | 指南与规则 |
| --- | --- | --- | --- |
| **OpenCode** | `opencode://<id>` | `OPENCODE_DB` / `~/.local/share/opencode/opencode.db` | [导出指南](https://agent-dump.xingkaixin.me/zh/guides/export-opencode-sessions/) · [V2 规则](docs/providers/opencode-v2.md) |
| **ZCode** | `zcode://<id>` | macOS `~/.zcode/cli/db/db.sqlite`、Windows `%USERPROFILE%\.zcode\cli\db\db.sqlite` | [读取规则](docs/providers/README.md#opencode-与-zcode) |
| **Claude Code** | `claude://<id>` | `CLAUDE_CONFIG_DIRS`、`CLAUDE_CONFIG_DIR` / `~/.claude`、`~/.claude*`、XDG `claude`、macOS Claude Desktop | [导出指南](https://agent-dump.xingkaixin.me/zh/guides/export-claude-code-conversations/) · [读取规则](docs/providers/README.md#claude-codeqoder-与-qoder-cn) |
| **Qoder** | `qoder://<id>` | `QODER_CONFIG_DIR` / `~/.qoder` | [读取规则](docs/providers/README.md#claude-codeqoder-与-qoder-cn) |
| **Qoder CN** | `qoder-cn://<id>` | `QODERCN_CONFIG_DIR` / `~/.qoder-cn` | [读取规则](docs/providers/README.md#claude-codeqoder-与-qoder-cn) |
| **Codex** | `codex://<id>`（`codex://threads/<id>`） | `CODEX_HOME` / `~/.codex` | [导出指南](https://agent-dump.xingkaixin.me/zh/guides/export-codex-session/) |
| **Kimi** | `kimi://<id>` | `KIMI_SHARE_DIR` / `~/.kimi` | [路径发现](docs/providers/README.md#路径发现) |
| **Kimi-Code** | `kimi-code://<id>`（子代理 `kimi-code://<id>.<agent_id>`） | `KIMI_CODE_HOME` / `~/.kimi-code` | [路径发现](docs/providers/README.md#路径发现) |
| **Cursor** | `cursor://<composer_id>`（兼容 `<requestid>`） | `CURSOR_DATA_PATH` / Cursor `User/globalStorage/state.vscdb` | [导出指南](https://agent-dump.xingkaixin.me/zh/guides/export-cursor-chat-history/) |
| **Droid** | `droid://<id>` | `FACTORY_HOME_OVERRIDE/.factory` / `~/.factory` | [路径发现](docs/providers/README.md#路径发现) |
| **Grok** | `grok://<id>` | `GROK_HOME` / `~/.grok` | [读取规则](docs/providers/grok.md) |
| **Pi** | `pi://<id>` | `PI_CODING_AGENT_SESSION_DIR` / `~/.pi/agent/sessions` | [读取规则](docs/providers/README.md#pi-与-oh-my-pi) |
| **Pi Roam** | `pi-roam://<id>` | `PI_ROAM_DATA_DIR` / 平台 Pi `pis/<name>`（`server/store.sqlite` + `workers/<id>/store.sqlite`） | [读取规则](docs/providers/pi-roam.md) |
| **oh-my-pi** | `omp://<id>` | `XDG_DATA_HOME/omp/sessions` / `~/.omp/agent/sessions` | [读取规则](docs/providers/README.md#pi-与-oh-my-pi) |
| **Gemini CLI** | `gemini-cli://<id>` | `GEMINI_CLI_HOME/.gemini/tmp` / `~/.gemini/tmp` | [导出指南](https://agent-dump.xingkaixin.me/zh/guides/export-gemini-cli-sessions/) |
| **DSH** | `dsh://<id>` | `DSH_HOME` / `~/.dsh` | [读取规则](docs/providers/README.md#dsh-1) |
| **Dim** | `dim://<id>` | `DIMCODE_HOME` / `~/.dimcode`、`~/.dimcode-alpha`、`~/.dimcode-nightly`（`rust/dimcode.sqlite`） | [读取规则](docs/providers/dim.md) |
| **DeepChat** | `deepchat://<id>` | `DEEPCHAT_USER_DATA_DIR` / DeepChat `app_db/agent.db`（未加密库） | [读取规则](docs/providers/README.md#deepchat-1) |
| **Cherry Studio** | `cherry://topic-<id>`、`cherry://session-<id>` | `CHERRYSTUDIO_USER_DATA_DIR` / CherryStudio 2.x `Data/cherrystudio.sqlite` | [导出指南](https://agent-dump.xingkaixin.me/zh/guides/export-cherry-studio-conversations/) |
| **MiniMax Code** | `minimax://<id>` | `MINIMAX_DATA_DIR` / `~/.minimax`（`v2/sqlite/runtime-state.sqlite`） | [读取规则](docs/providers/minimax.md) |
| **Antigravity CLI** | `antigravity-cli://<id>` | `AGY_CONVERSATIONS_DIR` / `~/.gemini/antigravity-cli/conversations` 及 T3 ACP | [读取规则](docs/providers/antigravity-cli.md) |

欢迎提交 PR 支持更多 AI 编码工具。除 MiniMax Code 外，标准化正文会去掉 `system-reminder` 和斜杠命令包装标签（`command-*`、`local-command-*`），裁掉行尾空白，并省略清理后为空的消息。

## 功能特性

- **快速定位历史工作**：全文搜索标题、消息、思考与工具状态；支持 `--here` 以及 `provider:`、`role:`、`path:`、`file:`、`model:`、`has:error`、`has:subagent`、`limit:` 结构化筛选。
- **按上下文阅读**：终端 TUI 浏览（`browse`）、直接打印 Session URI、有界游标分页 JSON（`read`），以及本地只读 stdio MCP 服务（`mcp`）。
- **友好导出与溯源**：导出整条会话或带定位符的上下文片段为 JSON、Markdown、离线单文件 HTML（`--format html --open`）或 raw，可选写入 YAML frontmatter（`--frontmatter`）与可读文件名（`--readable-names`）。
- **周期汇总**：支持内置 AI 汇总（`collect`），或免 API 配置生成预切分输入包（`--emit-bundle`）与提示词（`--emit-prompt`）交给外部 Agent。
- **稳定自动化**：统一的 `--json` 响应结构（`schema_version: 1`），明确区分 `ok`/`partial`/`error` 与未知字段，严守源数据只读。

## 安装

使用 `uv` 安装原生 Rust CLI：

```bash
uv tool install agent-dump
```

预构建包支持 macOS x64/arm64、Linux x64（glibc ≥ 2.17）和 Windows x64，安装无需 Rust 编译器。其他平台构建及旧 Python API 迁移见[源码构建与 Python API 迁移](docs/cli-compatibility.md#源码构建与-python-api-迁移)。

### 其他命令入口

| 用途 | 命令 |
| --- | --- |
| 使用 pip 安装 | `pip install agent-dump` |
| 使用 uvx 运行 | `uvx agent-dump --help` |
| 使用 npx 运行 | `npx @agent-dump/cli --help` |
| 使用 bunx 运行 | `bunx @agent-dump/cli --help` |

`bunx`、`npx` 和 npm/pnpm/Bun 安装均需 Node.js 22+。npm 包装器沿用 registry、认证、代理和 CA 配置并校验平台包 checksum。

npm 当前支持的平台：

<!-- native-targets:start -->
- `darwin-x64`
- `darwin-arm64`
- `linux-x64`
- `win32-x64`
<!-- native-targets:end -->

### 原生安装：curl、Homebrew 与 Scoop

**macOS / Linux 安装脚本**（校验 SHA-256 与版本，默认安装到 `~/.local/bin`，无需 sudo）：

```bash
curl -sSfL https://github.com/xingkaixin/agent-dump/releases/latest/download/install.sh | sh

# 指定版本或目录：
curl -sSfL https://github.com/xingkaixin/agent-dump/releases/latest/download/install.sh | AGENT_DUMP_VERSION=1.3.1 AGENT_DUMP_INSTALL_DIR="$HOME/.local/bin" sh
```

**Homebrew**（macOS x64/arm64 和 Linux x64）：

```bash
brew install xingkaixin/tap/agent-dump
brew upgrade agent-dump
```

**Scoop**（Windows x64）：

```powershell
scoop bucket add xingkaixin https://github.com/xingkaixin/scoop-bucket
scoop install xingkaixin/agent-dump
scoop update agent-dump
```

目前暂无 Linux ARM64、musl/Alpine 或 Windows ARM64 原生预构建包。

### 安装为 Agent skill

```bash
npx skills add xingkaixin/agent-dump
```

## 使用方法

运行 `agent-dump --help` 或 `agent-dump <子命令> --help` 查看对应帮助（支持 `--lang en|zh`）。

### 子命令总览

推荐使用子命令写法；原有 `--参数` 写法与单横线旧别名全部继续兼容，详见[兼容参考](docs/cli-compatibility.md#中文)。直接传入 `<URI>`（如 `agent-dump codex://SESSION_ID`）仍会在终端直接打印正文。

| 子命令 | 等同于 | 用途 |
| --- | --- | --- |
| `list [QUERY_URI]` | `--list` | 列出符合条件的会话，不导出 |
| `search <TERMS> [QUERY_URI]` | `--search <TERMS>` | 跨会话全文检索 |
| `browse [QUERY_URI]` | `--browse` | 打开终端会话阅读器 |
| `export [URI]` | `<URI> --format json` / `--interactive` | 导出指定 URI（默认 `json`），不传 URI 则进入交互式批量导出 |
| `head <URI>` | `<URI> --head` | 查看轻量元数据，不读取完整正文 |
| `read <URI>` | `<URI> --read` | 按预算与游标分段读取正文 |
| `read-prompt <URI>` | `<URI> --read-prompt` | 生成供外部 Agent 按需读取的提示词 |
| `collect [QUERY_URI]` | `--collect` | 按日期汇总、生成输入包或外部提示词 |
| `mcp` | `--mcp` | 启动严格只读的本地 stdio MCP 服务器 |
| `stats` | `--stats` | 会话、Token 与已记录费用统计（支持 `--group-by provider\|model\|day\|week\|month\|session`） |
| `providers` | `--providers` | 查看 Provider 能力矩阵与本地搜索路径 |
| `config <view\|edit>` | `--config <view\|edit>` | 查看或编辑 `config.toml` |
| `reindex` | `--reindex` | 强制重建本地 SQLite FTS5 索引 |
| `shortcut <NAME> [ARGS]` | `--shortcut <NAME> [ARGS]` | 运行配置中的快捷预设 |

### 常用示例

```bash
# 结合 --here 与结构化条件列出和筛选会话
agent-dump list --here --days 14
agent-dump list -q 'provider:codex,claude file:migrations/ has:error' --days 30
agent-dump list -q 'model:gpt-5 has:subagent limit:20' --json
agent-dump list 'agents://.?q=refactor&providers=codex,claude&file=auth&has=error&limit=20'

# 全文搜索与消息定位
agent-dump search 'auth timeout' --here --days 30
agent-dump search 'database locked' --locate --json -q 'provider:codex'

# 直接打印或导出到文件
agent-dump codex://SESSION_ID
agent-dump export codex://SESSION_ID --format json,markdown --frontmatter --readable-names --output ./sessions
agent-dump export codex://SESSION_ID --format html --open --output ./sessions
agent-dump export codex://SESSION_ID --format json --summary --output ./sessions
agent-dump export --here --format markdown --frontmatter --readable-names --output ./sessions

# 统计、Provider 检查、索引重建与配置管理
agent-dump stats --since 2026-03-01 --until 2026-03-31 --group-by model --json
agent-dump providers --json
agent-dump reindex
agent-dump config view
```

### 结构化查询过滤与 `--here`

`--query`（`-q`）按空白拆分字面词项，在标题与正文中不区分大小写匹配（与 `search` 一致）。出现任意结构化键时启用结构化解析（含空格的值需加引号）：

- `provider:<名称列表>` — 逗号分隔的 Provider 名称（发现前即生效，不扫描未选中的来源）
- `role:<角色列表>` — 限定在指定标准化角色（如 `user`、`assistant`）消息内匹配
- `path:<目录>`（别名 `cwd:`）— 按工作目录筛选（`path:.` 匹配当前目录）
- `file:<路径子串>` — 按会话涉及的文件路径子串筛选（索引 v6 原生支持；多个 `file:` 需同时命中）
- `model:<模型子串>` — 按会话或消息模型子串筛选
- `has:error` / `has:subagent` — 筛选存在工具报错或子 Agent 调用的会话
- `limit:<数量>` — 限制最终全局结果数（正 64 位整数）

`--here` 是 `path:.` 的快捷参数，适用于 `list`、`search`、`browse`、`export`（交互）、`stats` 和 `collect`，不能与 `--query` 中的 `path:`/`cwd:` 或 `agents://` 查询 URI 混用。

对应的 `agents://` 查询 URI 参数：`agents://<path>?q=<关键词>&providers=<名称>&roles=<角色>&file=<路径子串>&model=<模型子串>&has=<标记>&limit=<数量>`（不能与 `-q/--query` 同时使用）。

### 友好 Markdown 导出（`--frontmatter` 与 `--readable-names`）

两个参数均默认关闭（不改变既有导出行为），支持 `export` / URI 模式（整条会话与 `--message` 片段）、`--interactive` 和 `browse`。其中 `--frontmatter` 要求 `--format` 包含 `markdown`，`--readable-names` 要求至少包含一种文件导出格式（均支持与 `print` 组合，如 `--format print,markdown`）。在非导出模式（`mcp`、`list`、`search`、`head`、`read`、`read-prompt`、`collect`、`stats`、`providers`、`reindex`、`config` 及 `--message --json`）以及纯打印或不含 Markdown 的不适用组合下，都会明确报错拒绝。

- **`--frontmatter`**：在导出的 Markdown 文件顶部写入安全 YAML 转义的 frontmatter（`---\n...\n---\n\n`），包含规范化 `uri`（`scheme://<id>`）、`provider`、`id`、`title`（非空时）、UTC ISO 8601 格式的 `created_at` / `updated_at`、已知的 `project` / `working_directory`、`model` 与精确 `message_count`（未知时省略）。`--message` 片段导出还会附带 `locator`、`range`（`"<start>-<end>"`）和 `status`（`"ok"` | `"partial"`）。
- **`--readable-names`**：生成确定性且抗碰撞的文件名 `<YYYY-MM-DD>-<slug>~<hash16><后缀>`（基于本地 `created_at` 日期、最长 48 字符的 ASCII 小写标题 slug（为空时回退 `"session"`）以及 `session.id` 的 16 位（64-bit）SHA-256 十六进制前缀）。`~` 分隔符保证可读文件名与默认按会话 ID 导出的命名空间严格不相交，并保留所有路径安全检查（禁止保留设备名、禁止符号链接、禁止写入 Provider 源目录）。由于文件名反映会话的 `created_at` 与 `title`，若会话标题或回退创建日期后续变化，再次导出会按新名称写出文件且不删除此前已导出的旧文件。

```bash
agent-dump export codex://SESSION_ID --format markdown --frontmatter --readable-names --output ~/Obsidian/AI-Sessions
```

### 离线单文件 HTML 导出（`--format html` 与 `--open`）

`--format html` 将完整会话或 `--message` 片段渲染为无外部网络请求的独立 HTML5 页面，支持工具调用与思考过程折叠、轮次跳转以及浅色/深色主题切换。与 `--format` 中的 `html` 搭配传入 `--open` 可在默认浏览器中预览（批量导出最多打开一个标签页；无图形界面环境会输出警告而不影响导出结果）。

### 本地 stdio MCP 服务器

`agent-dump mcp` 启动严格只读的本地 stdio MCP 服务器，通过 stdin/stdout 以按行分隔的 JSON-RPC 2.0 通信（诊断仅输出到 stderr），暴露 5 个只读工具：

- `list_sessions` — 列出候选会话（参数：`days`/`since`/`until`、`time_field`、`provider`、`path`、`query`、`limit`；`role:`、`file:`、`model:`、`has:` 等结构化条件通过 `query` 传入，例如 `{"query": "role:user has:error"}`）
- `search_sessions` — 全文检索（参数：`terms`，可选 `days`/`since`/`until`、`time_field`、`provider`、`path`、`query`、`limit`，以及 `locate: true` 返回消息定位符）
- `head_session` — 获取单条会话轻量元数据
- `read_session_page` — 有界游标分页读取正文（`limit`、`max_chars`、`order`、`role`、`match`、`since`、`until`、`details`、`cursor`）
- `get_message_context` — 读取消息定位符前后上下文（`before`、`after`）

MCP 客户端配置示例（Claude Desktop、Cursor、Codex 等）：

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

`mcp` 会拒绝无关 CLI 参数（`--json`、`--list`、`--output`、`--frontmatter`、`--readable-names`、会话 URI 等）。

### 周期汇总与外部 Agent 交接

`collect` 按本地日期收集 user/assistant 可见文本（优先级：显式 `--since`/`--until` > 显式 `--days` > 当天），既可调用内置 AI 生成报告，也可免 API 配置交给外部 Agent：

```bash
# 内置 AI 汇总或预览工作量
agent-dump collect --since 2026-03-01 --until 2026-03-07 --save ./reports/weekly.md
agent-dump collect --collect-mode insight --dry-run
agent-dump shortcut ob 20260408

# 推荐的外部 Agent 交接方式：确定性预切分输入包（无需 API 配置）
agent-dump collect --since 2026-03-01 --until 2026-03-07 \
  --emit-bundle --output ./bundle-2026-03-01 --save ./reports/weekly.md --json

# 单文件提示词交接与静态清单校验
agent-dump collect --since 2026-03-01 --until 2026-03-07 \
  --emit-prompt --output ./prompt.txt --save ./reports/weekly.md
agent-dump collect --verify-manifest ./prompt.txt --json
```

**`--emit-bundle`** 写出确定性的预切分输入目录（包含 `INSTRUCTIONS.md`、`manifest.json` 以及保留 `<uri>#msg-<N>` 定位符的 `units/`），外部 Agent 可直接读取单元文件，无需手写分页脚本或 `text_spans` 切片：

- 必须指定 `--output <DIR>` 指向 Provider 源目录之外的新建或空私有目录（`0700`；拒绝非空目录、`..` 路径与符号链接）。
- 支持 `--json`（返回 `manifest_path`、`instructions_path`、`session_count`、`unit_count`；无匹配时 `manifest_path` 为 `null`）。
- 与 `--dry-run`、`--emit-prompt`、`--verify-manifest` 互斥。

**`--emit-prompt`** 生成自包含提示词与逐会话 `read` 命令（默认输出 stdout，传 `--output` 原子落盘；读取前可用 `collect --verify-manifest <FILE> --json` 静态校验清单完整性）。

#### collect 覆盖范围

- 仅汇总请求本地日期范围内的 user/assistant 可见文本（跨日会话拆成每日单元；排除 system/developer/tool 消息、思考、计划、工具状态以及无时间或推测时间的文本）。
- Provider 发现失败与单会话读取/摘要失败分别统计；部分失败时继续产出并在报告中明确注明缺口与遗漏 URI。
- 单块上限 3,200 个 Unicode 字符，分块摘要每组最多 8 份归并，单次模型输入上限 64,000 字符；输出被 token 上限截断按失败处理。
- `pm` 模式仅合并同一天且工作目录相同的会话；`insight` 模式保留单会话独立归属。

### 按最近活动查找会话

在 `list`、`search`、`browse` 和交互式 `export` 中，`--days` 与 `--since`/`--until` 默认按 `updated_at` 筛选，可命中近期有新活动的旧会话。显式 `--since`/`--until` 覆盖 `--days`（仅传 `--since` 截至今天；仅传 `--until` 默认从当月 1 日开始）。加 `--time-field created` 改为按创建时间筛选排序。`stats` 始终按创建时间；`collect` 按文本段本地日期。

### 机器可读输出

在 `list`、`search`、`stats`、`providers`、`head`、`read`、`--message` 上下文、`collect --emit-bundle` 或 `collect --verify-manifest` 中加 `--json`，可向 stdout 输出单个 JSON 对象（`schema_version: 1`），诊断与进度仅输出到 stderr。

```bash
agent-dump list --json
agent-dump search 'timeout' --json -q 'provider:codex'
agent-dump stats --json
agent-dump head codex://SESSION_ID --json
agent-dump providers --json
agent-dump collect --verify-manifest ./prompt.txt --json
```

- 响应包含 `schema_version: 1`、`kind`、`status`（`ok`/`partial`/`error`）、`data`，以及按需返回的 `failed_providers`、`failed_sessions` 和 `error`。
- 未知目录、模型和消息数保持为 `null`；时间统一采用 UTC ISO 8601。
- 无匹配返回空数组且退出 `0`；无可用来源且未限定 Provider 时退出 `1`。

### 消息定位与上下文

```bash
agent-dump search 'database locked' --locate --json -q 'provider:codex'
agent-dump codex://SESSION_ID --message 'REVISION:POSITION' --before 2 --after 3
agent-dump codex://SESSION_ID --message 'REVISION:POSITION' --json
agent-dump export codex://SESSION_ID --message 'REVISION:POSITION' --before 2 --after 3 --format json,markdown --frontmatter --output ./excerpts
```

将 `search --locate` 返回的 `locations[].locator` 原样传给 `--message`。上下文默认前后各 3 条（自动截断到会话边界）。定位符过期会在写文件前报错拒绝。上下文导出文件名为 `<stem>.messages-<start>-<end>.json` / `.md` / `.html`（保留规范化 URI、定位符、范围与状态），支持 `json`、`markdown` 和 `html`。

### 按需读取与 Agent 读取提示词

```bash
# 生成供外部 Agent 按需读取的说明（不读取本地来源）
agent-dump read-prompt codex://SESSION_ID

# 直接分页读取
agent-dump read codex://SESSION_ID --order asc --limit 20 --max-chars 12000 --json
agent-dump read codex://SESSION_ID --cursor '<data.next_cursor>' --json
agent-dump read claude://SESSION_ID --role user --match '数据库迁移' --details --json
agent-dump read codex://SESSION_ID --since 2026-01-14 --until 2026-01-16 --json
```

- 支持 `--limit`（`1..100`，默认 `20`）、`--max-chars`（`1..100000`，默认 `12000`）、`--order`（默认 `desc`，可选 `asc`）、`--role`、`--match`（字面短语）、`--details`（加入思考/计划/工具详情）、`--since`/`--until`（按本地日期筛选可见文本，与 `--details`/`--cursor` 互斥）。
- 使用 `--cursor` 续读时必须**单独传入**（不可重设筛选或预算参数），直到顶层 `has_more=false` 且 `data.next_cursor=null`。
- 未加 `--details` 时返回 `text_spans`（`date`、`start`、`end`），便于精确按日切片。

### TUI 会话阅读器

```bash
agent-dump browse
agent-dump browse --here --days 30
agent-dump browse --search "database lock" --format markdown --frontmatter --readable-names --output ./exports
```

`browse`（及终端中的 `export` / `--interactive`）打开带顶部筛选条的双栏 Ratatui 阅读器（窄于 90 列时按 `Tab` 切栏），严格只读。

- `↑`/`↓` 或 `j`/`k`：移动或滚动 · `Enter`/`→`（列表区）：进入正文 · `←`：返回列表 · `Tab`：切换栏 · `PageUp`/`PageDown`/`Home`/`End`：翻页与跳首尾。
- `s`：在当前范围搜索会话 · `/`：会话内字面查找 · `c`：清空搜索词（保留其他筛选）· `n`/`N`：下一条/上一条命中。
- `Enter`（正文区）：展开或收起当前焦点块的工具详情（折叠态以紧凑 `✓`/`✗`/`·` 状态摘要行显示）· `t`：切换全部块的工具详情。
- `y`：复制会话 URI（OSC 52）· `Y`：复制当前消息或摘录正文（OSC 52）· `C`：复制带 `source: <uri>#msg-<start>-<end>` 出处头的 Markdown 摘录（OSC 52）。
- `.`：切换当前目录（`--here`）筛选（查询已固定其他 `path:`/`cwd:` 时不可切换）· `p`：循环切换来源筛选 · `d`：循环切换天数窗口（`7` → `30` → `90` → `365`，包含启动时指定的自定义 `--days`；指定 `--since`/`--until` 时固定）· `f`：切换 `has:error` 筛选 · `r`：原地刷新并清缓存。
- `x`：预览命中消息及前后各 3 条（`+`/`-` 调半径，`x`/`Esc` 退出预览）。
- `空格`：标记批量导出会话 · `e`：导出预览范围、已标记会话或当前会话（遵循 `--format`、`--output`、`--frontmatter`、`--readable-names`，默认 `json`，不支持 `print`）。
- `?`：查看帮助与当前范围 · `q`/`Esc`/`Ctrl-C`：退出。

### 典型错误与退出码

结构化诊断遵循 `--lang en|zh`，给出结论、已检查路径或能力差距以及下一步建议。

| 退出码 | 含义 |
| --- | --- |
| `0` | 成功完成——包括结果本就为空（时间窗内无会话、搜索无命中）以及交互批量导出部分成功。 |
| `1` | 无法完成——本机无任何 Provider 数据、指定 Provider 读取失败且无其他结果、URI 未命中、交互导出全部失败或参数冲突。 |
| `2` | 参数解析错误（未知参数、非法的 `--format` 或 `--days` 值）。 |

### 配置文件

默认路径：`~/.config/agent-dump/config.toml`（macOS/Linux）或 `%APPDATA%/agent-dump/config.toml`（Windows）。写入时保留注释与顺序，权限设为 `0600`。

```toml
[ai]
provider = "openai" # openai | anthropic
base_url = "https://api.openai.com/v1"
model = "gpt-4.1-mini"
api_key = "sk-..."
reasoning = "off" # off | default

[ai.extra_body]
# 深度合并到请求体的厂商自定义参数（如 reasoning_effort = "low"）

[collect]
summary_concurrency = 4 # 1-32

[export]
output = "../exports" # 相对路径从当前执行目录解析

[shortcut.ob]
params = ["date"]
args = [
  "--collect",
  "--save", "~/Notes/Inbox/{year}/{year_month}/agent-dump-collect-{date}.md",
  "--since", "{date}",
  "--until", "{date}",
]

[agent.claudecode]
deny = ["/path/to/private/project"] # 仅对 collect 生效的排除目录
```

- `[ai].reasoning = "off"`（默认）关闭模型思考模式（`enable_thinking: false` / `thinking: {type: "disabled"}`）；`"default"` 沿用服务端默认。
- `[agent.<name>].deny` 仅用于 `collect`；TOML 或排除路径非法时会在发现前中止。
- `[shortcut.<name>]` 按位置 `params` 展开 `args`；传入 `date` 时自动派生 `{year}`、`{month}` 与 `{year_month}`。

### 完整参数参考

| 参数 | 说明 | 默认值 |
| --- | --- | --- |
| `uri` | 会话 URI（如 `codex://<id>`）或 `agents://` 查询 URI | - |
| `--list`、`--search`、`--browse`、`--interactive`/`-i`、`--head`、`--read`、`--read-prompt`、`--collect`、`--mcp`、`--stats`、`--providers`、`--config`、`--reindex`、`--shortcut` | 显式模式参数（等同上方各子命令） | 显示帮助 |
| `--days`, `-d` | 回溯正整数天数（未指定 `--since`/`--until` 时生效） | `7`（`collect` 为当天） |
| `--since`, `--until` | 本地日期闭区间（`YYYY-MM-DD` 或 `YYYYMMDD`），覆盖 `--days` | - |
| `--time-field` | `list`/`search`/`browse`/`interactive` 的时间依据：`updated` 或 `created` | `updated` |
| `--query`, `-q` | 关键词与结构化筛选（`provider:`、`role:`、`path:`、`file:`、`model:`、`has:`、`limit:`） | - |
| `--here` | 筛选当前工作目录（等同 `path:.`） | 关闭 |
| `--format` | 逗号分隔：`json`、`markdown`（`md`）、`html`、`raw`、`print` | URI 为 `print`，`export <URI>` / 交互为 `json` |
| `--output` | 导出根目录、`--emit-prompt` 路径或 `--emit-bundle` 目录 | 配置 `export.output` 或 `./sessions` |
| `--open` | 在默认浏览器中打开导出的 HTML 页面（需 `--format` 包含 `html`） | 关闭 |
| `--frontmatter` | 在导出的 Markdown 文件顶部写入 YAML 元数据 frontmatter | 关闭 |
| `--readable-names` | 使用 `<YYYY-MM-DD>-<slug>~<hash16>` 可读导出文件名 | 关闭 |
| `--summary` | 为 URI JSON 导出生成 AI 摘要（需配置且包含 `json`） | 关闭 |
| `--group-by` | `stats` 分组维度：`provider`、`model`、`day`、`week`、`month`、`session` | `provider` |
| `--json` | 向 stdout 输出机器可读 JSON 结构 | 关闭 |
| `--locate` | 在 `search` 结果中包含消息定位符 | 关闭 |
| `--message`、`--before`、`--after` | 读取或导出定位符上下文（`before`/`after` 默认 `3`） | - |
| `--limit`、`--max-chars`、`--order`、`--role`、`--match`、`--details`、`--cursor` | `read` 有界分页选项 | `20` 条 / `12000` 字 / `desc` |
| `--collect-mode`、`--save`、`--dry-run`、`--emit-prompt`、`--emit-bundle`、`--verify-manifest` | `collect` 模式、保存路径、预览、外部交接与清单校验 | `pm` |
| `--no-metadata-summary` | 在 `list` 和 `interactive` 中隐藏元数据摘要行 | 关闭 |
| `--lang` | 强制 CLI 语言（`en` 或 `zh`） | 自动检测 |
| `--version`（`-v`）、`-h`/`--help` | 显示版本或帮助并退出 | - |

兼容别名（`-days`、`-query`、`-format`、`-output`、`-summary`、`-config`、`-since`、`-until`、`-page-size`、`--capabilities`、`cwd:`、旧式 `agent:keyword`）继续支持，详见 [docs/cli-compatibility.md](docs/cli-compatibility.md#中文)。

## 项目结构

```text
Cargo.toml              # Workspace、共享依赖/lint 与 CLI 发布版本
rustfmt.toml            # Stable Rustfmt，edition 2024，80 列
src/                    # CLI 工作流、Collect、MCP 服务器与 Ratatui 终端界面
crates/agent-dump-core/ # Providers、会话模型、查询引擎、FTS5 索引与导出引擎
resources/              # 内嵌多语言文案与提示词
tests/cli/              # Rust CLI 契约测试
tests/tooling/          # 打包与发布配置校验
scripts/                # CLI 性能基准与配对评估脚本
packaging/              # Maturin 构建与安装校验
npm/                    # Node 包装器与平台包
docs/                   # Provider 规则、CLI 兼容参考与维护指南
web/                    # 官网落地页
```

## 开发

```bash
cargo build --locked --release
cargo test --locked --workspace
just isok        # 完整本地 CI（Rustfmt、Clippy -D warnings、测试、Ruff、ty、npm、web）
just lint        # Rustfmt、Clippy、Ruff
just check       # 类型检查
just test        # Workspace 与 CLI 契约测试
```

两个 crate 统一继承 `Cargo.toml` 的 workspace lint：`unsafe_code = "deny"`、`clippy::all = "deny"`、`clippy::pedantic = "deny"`、`clippy::nursery = "warn"`（以 `-D warnings` 门禁执行）。

## 发布

在 `Cargo.toml` 单一位置更新版本号，合并到 `main` 后推送 `vX.Y.Z` 标签。[`release.yml`](./.github/workflows/release.yml) 会通过 OIDC/Trusted Publishing 发布 PyPI wheel、GitHub Release 原生二进制与 `@agent-dump/cli` npm 包，随后由 `distribution.yml` 同步 Homebrew 与 Scoop。

## 许可证

MIT
