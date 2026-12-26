# 更新日志

## [未发布]

## [1.3.1] - 2026-12-26

### 新增功能

- 新增 **Pi Roam** Provider（主会话 URI `pi-roam://<session_id>`，子代理会话 URI `pi-roam://<session_id>.<conversation_id>`）：以只读方式读取 `server/store.sqlite` 与 `workers/<id>/store.sqlite`，支持 `PI_ROAM_DATA_DIR` 覆盖与各平台默认目录、Fork 子代理去重、`pi__subagents__tools__*` 与 `codemode` 父子关联及正文清洗 (#668)。

### 问题修复

- 修复 `DiscoveryCache` 符号链接检查越过 Provider 根目录向上遍历的问题，避免 `/tmp` 等带符号链接的共享父目录导致发现缓存失效 (#675)。
- 为 `collect` 的 LLM 请求增加 `Retry-After` 退避与传输超时，提升弱网环境下的重试稳定性 (#671)。
- 配色检测优先解析有效的 `COLORFGBG` 再探测 OSC 11，并将 OSC 11 探测超时从 1000 ms 收紧至 80 ms，避免不支持 OSC 11 的 PTY 启动卡顿 (#672)。

### 变更

- 全面加速 SQLite、Cursor、桌面端与 Pi Roam 的发现与 `stats` 统计：为 OpenCode/ZCode、Cursor、Cherry Studio、DeepChat 与 MiniMax 增加按会话粒度的指纹校验、独立缓存失效与批量 SQL 用量提取；以零 DOM visitor 流式解析 Cursor `composerData`/bubble、OpenCode 旧版记录与 Cherry 摘要；通过 `Readers` 复用 SQLite 连接池并消除相关子查询和全表排序；为 Pi Roam 引入打开前剪枝、并行 worker 探测与按会话目录摘要缓存 (#673, #677)。
- 全面加速文件型 Provider、全文搜索、MCP 服务与游标分页读取：消除 Codex 与 Gemini CLI 的二次方工具/补丁/子会话查找；向 Kimi、Kimi-Code、DSH 与 Grok 下推 `Window::Updated` 剪枝与零 DOM 流式元数据扫描 (#675)；FTS5 批量清空/并行重建、用 `json_each` 覆盖索引消除超过 64 键后的全表扫描断崖、下推 `role:`/`limit:`/`path:` 过滤并经由 `search_with_facets` 合并关键词与结构化查询 (#674)；新增 SWAR ASCII 大小写无关搜索、超大消息分片检查点、有界偏移索引 CLI 游标磁盘缓存，以及 `agent-dump mcp` 跨请求持久化缓存与流式 JSON 输出 (#676)。
- 加速 `collect`、离线 HTML/raw 导出与 `browse` TUI：剪枝晚于 `--until` 的会话、按大文件优先调度、并行写入 `--emit-bundle` 并复用日志句柄与工作池流水线归约 (#671)；HTML 导出改为经 `BufWriter` 直接流式输出并加入有界单趟 `safe_line_limit`、`content-visibility` 与 128 KiB raw 缓冲拷贝；`browse` 延迟折行大块正文与展开的工具组、缓存会话列表项并直接从已加载会话导出 (#672)。
- 优化离线 HTML 导出与官网排版层级、行宽及字体回退指标（预加载 `mono-500`），改进官网悬浮滚动条、边缘渐隐、深色表面 `color-scheme` 与功能演示 Collect 状态同步，并补齐 Playwright E2E 测试 (#669, #670)。

## [1.3.0] - 2026-12-21

### 新增功能

- 为 `agent-dump stats` 新增已记录 Token 与费用汇总（含输入、输出、缓存读取/写入、总 Token 及已记录美元费用，明确统计未标价会话而不做估算）、`--group-by <provider|model|day|week|month|session>` 分组视图与持久化 SQLite 用量缓存（`usage-cache.db`，`stats` 与 `reindex` 期间并行刷新），支持逐消息多模型归属并向后兼容地扩展 schema v1 `--json` 字段 (#665)。
- 新增零网络请求的离线单文件 HTML5 导出（`--format html`），覆盖完整会话与 `--message` 片段，提供可折叠的工具调用/思考/计划块、轮次跳转、浅色/深色主题与 XSS/双向控制字符转义；配套新增 `--open` 默认浏览器预览（批量导出最多打开一个标签页，无图形界面环境输出警告且不影响导出）(#664)。
- 重新设计 `browse` 会话阅读器与交互式 `config edit` 终端界面：清晰区分键盘焦点、已标记会话、搜索命中与当前导出目标，按任务分组快捷键；编辑配置时保持所有字段可见、遮罩 API Key，并支持左右方向键切换水平选项 (#634)。
- 增强 Codex 解析：将 `event_msg.item_completed` 工具完成事件与 V8 exec 调用、异步单元、wait 调用及后台 PTY 对齐，保留 MCP 服务命名空间，解析 `response_item.agent_message` 及用户/计划/yield 图片，识别非零退出码与 JSON 工具错误，跟踪 `thread_settings_applied.model`，并跳过派生子会话重放的父会话标题 (#640)。
- 增强 Antigravity CLI 解析：解析 step 15 规划器推理内容、step 101 swarm/任务系统通知（不计入 collect，仅在无用户提问时作为回退标题）以及 step 17 API 错误提示，并过滤非正值的 Go 零值时间戳以回退到正向步骤时间或文件修改时间 (#636)。

### 问题修复

- 在 Unix 终端通过 OSC 11 配合 DA1 哨兵自动检测终端真实背景色（不支持或非 Unix 时回退至 `COLORFGBG`），使未设置 `COLORFGBG` 的浅色终端（Ghostty、macOS Terminal、WezTerm、Alacritty、Kitty、VS Code 等）自动选用浅色 TUI 配色 (#635)。
- 读取 OpenCode V2 `session_part` 记录 (#637)；关联 Grok 并行子 Agent、规范化搜索工具并采用 `timestamp_us` (#638)；支持 Pi / oh-my-pi 的 `context_edit`（含大文件活跃分支标题与模型解析）、推理用量、codemode 调用与错误轮次 (#639)。
- 剥离 T3 Code 用户提示词包装标签（忽略 Markdown 行内代码中的标签），跳过 Claude Code `<synthetic>` 模型并关联并行子 Agent，规范化 DeepChat `imgcache` 引用、派生调用与错误块，并升级解析缓存与搜索索引签名版本 (#641)。

### 变更

- 全面加速会话发现、索引、查询与 MCP 循环：新增带命名空间键与符号链接防护的持久化增量 SQLite 发现元数据缓存 (#631)；搜索索引 schema 升级至 v7（`detail=column`、`tokenize='ascii'`），在并行 Rust worker 中完成三元组与 CJK 分词去重并提供范围无关的 BM25 风格排序 (#630)；纯结构化 facet 查询在建索引前先按路径过滤 (#644)；向 Codex、Claude Code、Grok、DeepChat、Antigravity、Cursor、SQLite、Cherry Studio 与 Gemini CLI 发现链路下推 `Window::Updated` 时间窗并采用零 DOM 流式扫描或批量查询 (#632, #649, #660, #663, #666)；在 `mcp` 服务循环中缓存已解析会话与修订版本 (#650)。
- 重构内部公共能力：抽离路径包含检查、文件时间戳、SQLite 缓存初始化与 serde 流式读取公共辅助函数，使 Provider 注册与打开工厂不可失败，抽取 `browse` 重载/重扫辅助逻辑，并统一经由 `write_transcript` 渲染对话 (#645–#647, #658, #659, #661)。
- 更新产品落地页与中/英/日文指南（全面采用子命令、补充 MCP / `--emit-bundle` / `--frontmatter` / `--readable-names`、修复 Obsidian 指南失效锚点并同步 `llms.txt`），新增可选的 Web Audio 触感音效及顶栏开关，并强化键盘与无障碍体验（深色焦点/对比度 token、可聚焦命令块与表格、共享暂停控制、live region、稳定 `aria-pressed` 开关以及功能演示 tablist 漫游 tabindex 与方向键导航）(#643, #648, #652, #653, #655–#657)。
- PR CI 移除容易排队超时的 macOS runner，同时保留 `main` 分支 macOS arm64 与发版全平台矩阵验证 (#642)；更新 Rust、Python（`ty`）、Web（`astro` 7.5.2、字体、`pnpm`）及 GitHub Actions 依赖 (#627–#629, #633, #654)。

## [1.2.14] - 2026-12-11

### 新增功能

- 新增内置本地 stdio MCP 服务器（`agent-dump mcp` / `--mcp`），不引入额外外部依赖，通过按行分隔的 JSON-RPC 2.0（支持 `2024-11-05` 与 `2025-06-18`）暴露 5 个工具（`list_sessions`、`search_sessions`、`head_session`、`read_session_page`、`get_message_context`），返回 schema v1 JSON 包装并保持 Provider 源数据只读 (#621)。
- 在 `--query` 与 `agents://` 查询 URI 中新增结构化筛选维度（`file:`、`model:`、`has:error`、`has:subagent`），搜索索引 schema 升级至 v6（新增 `session_facets` 表并自动重建，保持进程内回退扫描行为一致），并在所有支持查询的子命令中新增 `--here`（`path:.`）快捷参数 (#622)。
- 新增确定性 `collect --emit-bundle --output <DIR>` 输入包生成，按本地活动日期预切分可见 `user`/`assistant` 文本为 `units/<YYYY-MM-DD>/...`、`INSTRUCTIONS.md` 与 `manifest.json`（含 SHA-256 校验、`<uri>#msg-<N>` 定位符与覆盖缺口信息），并增加源目录保护、符号链接/`..` 拦截与 `0700`/`0600` 权限校验；同步升级 `skills/agent-dump/SKILL.md` 为任务导向配方 (#623)。
- 升级 `browse` 终端阅读器：新增顶部交互式筛选栏（`.` 切换 `--here`、`f` 切换 `has:error`，配合 `p`/`d`/`s`）、单行紧凑工具调用摘要（`✓`/`✗`/`·`）与 `Enter` 单块展开/折叠、`C` 一键复制带 `source: <uri>#msg-<start>-<end>` 引用的 Markdown 片段（OSC 52）、窄屏自适应模型提示，以及更清晰的 User/Assistant 角色对比 (#624)。
- 新增可选 Markdown 导出选项 `--frontmatter`（为完整会话与 `--message` 片段添加无损 YAML 转义的 frontmatter）和 `--readable-names`（生成确定性防冲突文件名 `<YYYY-MM-DD>-<slug>~<hash16>`），默认关闭并提供格式感知的冲突校验 (#625)。

### 变更

- 将 19 个 Provider 的路径发现与读取规则抽离至中英文 `docs/providers/README.md`，统一 `README.md` 与 `README_zh.md` 为子命令优先示例，并精简冗余 Agent 指令与废弃的站点更新标志字段 (#613, #625)。
- 升级产品落地页与指南库：新版定位 Hero、面向开发者与 AI Agent 的双受众 Quick Start、交互式 Workbench 预览、AVIF/WebP 视觉资源、移动端适配及 SEO/转化优化，新增 Cursor、Gemini CLI、OpenCode 与 Cherry Studio 中英文导出指南及 Cursor、OpenCode 日文指南 (#605–#607, #611, #619, #620)。
- 恢复 CI 的 Windows Cargo 缓存并接入 `mbx` 增量构建缓存；更新 Rust、Python（`ty` 1.0.0、`ruff`）、Web（`astro`、`tailwindcss`、`@playwright/test`、`sharp`）及 GitHub Actions 依赖 (#608–#610, #614–#618)。

## [1.2.13] - 2026-11-24

### 变更

- 在保持所有可观察行为不变的前提下降低 CLI 延迟、峰值内存与发布二进制体积：在 release profile 启用 thin LTO、单 codegen unit 和符号裁剪（二进制体积约减 21.5%）；将 Codex 最近会话扫描改为 64 KiB 反向扫描器（大 JSONL 峰值 RSS 约降 83%），并为 Codex 和 SQLite V2 引入零 DOM serde visitor；将 FTS5 索引更新合并为单事务并按 `ByteBudget` 限制并发读取；JSON 与 Markdown 导出直接流式写入 64 KiB 缓冲。配对基准中 list、stats、search、export 和 collect 提速约 1.5–2.4 倍 (#603)。
- 将落地页的 React 交互组件替换为原生 Astro 与纯 TypeScript，拆分落地页与指南样式表并压缩内联 JSON-LD，落地页 JS 传输量约降 96%，总传输量约降 55% (#603)。
- 新增 Codex 与 Claude Code 导出指南的日文翻译及未翻译文章回退展示，优化英文指南 SEO 元数据并补充标准化 JSON 导出字段与 `--format raw` 说明，同时增加页脚作者博客链接、`Person` JSON-LD 和中文指南延伸阅读链接 (#601, #602)。
- 更新 Rust 依赖（`rusqlite` 0.43、`nix` 0.32、`jiff` 1.0.1、`regex` 1.13.2）(#598–#600)。

## [1.2.12] - 2026-11-20

### 新增功能

- list、search、browse、interactive 和 stats 支持用 `--since`/`--until` 按本地日期筛选（`YYYY-MM-DD` 或 `YYYYMMDD`），优先级与 collect 一致：显式日期覆盖 `--days`，只传 `--since` 时截止到今天，只传 `--until` 时从当月 1 日开始。日期无效或 `since > until` 时以退出码 `1` 失败 (#590)。
- `--read` 分页支持用 `--since`/`--until` 按本地日期筛选。无日期和推断时间的片段被排除，保留原始消息位置与 locator，游标会携带日期筛选。日期筛选不能与 `--details`、`--cursor` 或 `--read-prompt` 同时使用 (#595)。
- 每个子命令提供聚焦的本地化 `--help`，包含用法、可用参数、约束和示例。参数冲突诊断会指出具体冲突的参数或当前模式，退出码和输出流不变 (#588)。
- `--browse` 中按 `r` 原地刷新会话发现，`Y` 通过 OSC 52 复制当前消息正文或预览的片段，`p` 循环切换 Provider 筛选，`d` 循环切换回溯天数 (#593)。

### 问题修复

- `--browse --time-field created` 现在按创建时间排序、分组和显示行时间，不再使用更新时间 (#589)。

### 变更

- 多个 Provider 的会话发现改为并行执行，诊断、失败和错误仍按 Provider 注册顺序输出；配对基准中跨全部 Provider 的 `list`/`stats` 约快 1.4 倍 (#587)。
- 含 `i` 的词、Unicode 大小写折叠变体、中英文混合词，以及短词加长词的搜索改走 FTS5 和 BM25 排序，不再全表扫描。搜索索引 schema 升级到 v5，已有索引自动重建；热读取使用 WAL，不再开启写事务 (#591)。
- 为中英文文案目录增加 key 一致性、占位符一致性和 Rust 源码引用检查 (#592)。

## [1.2.11] - 2026-11-17

### 新增功能

- 使用 `--collect --emit-prompt --output <PATH>` 将 collect 交接提示词直接保存到文件，避免命令工具截断输出。文件采用原子写入，目录目标自动生成带日期的文件名，任务元数据保留查询筛选条件 (#579)。
- 使用 `--collect --verify-manifest <FILE>` 静态校验已保存的交接提示词，可输出 JSON，无需加载配置或发现 Provider。读取会话前，检查结束标记、重复 JSON 键、候选数量、唯一会话 URI、Unicode 长度和读取命令对应关系 (#580)。

### 变更

- 在提示词、README 和 Agent recipes 中明确交接分页、仅携带游标的续读方式，以及相对消息片段的 `text_spans` 切片规则。补充先读取全部候选再筛选，以及通过搜索和带引用导出复用历史工程纠正的流程 (#581)。
- 扫描 Codex 长 JSONL 记录和分页读取会话时减少重复复制，跳过未使用的 Codex 尾部投影，并在 collect 各阶段复用 HTTP 连接 (#583)。
- 大量会话的 collect 扫描减少进度输出频率 (#579)。
- 落地页部署生成 Cloudflare Build Output v1，兼容 `cf 1.0.0-rc.0`。
- 更新 Rust 依赖（含 Jiff 1.0）、Python 开发工具、Astro、Playwright、pnpm 和 CI setup actions (#584, #585)。

## [1.2.10] - 2026-11-15

### 新增功能

- 除常规 Antigravity CLI 会话外，同时发现 T3 Code 管理的隔离 Antigravity ACP 会话。各来源独立读取摘要库；`T3CODE_HOME` 可指定 T3 的自定义目录，`AGY_CONVERSATIONS_DIR` 保留显式选择来源的行为 (#570)。

### 问题修复

- Antigravity CLI：从原生元数据补全缺失的工作目录和主请求模型名，多工作区会话选择活跃目录；保留分段用户输入和上下文 URI，并用子 Agent 名称补全缺失的标题 (#570, #571)。
- Antigravity CLI：保留已知工具结果和显式错误，关联成功的 `swarm add` 调用创建的子会话。未知数值工具状态仍保持 `unknown` (#571)。
- OpenCode V2：从 `sessionId` 或 `sessionID` 关联 `task` 和 `subagent` 子会话，并保留 `invalid` 工具错误 (#571)。
- Kimi-Code：以 `<system>ERROR:` 开头的兼容工具结果标记为失败。DeepChat：导出前解码 JSON 字符串形式的工具响应 (#571)。
- 全文搜索除工具输入和输出外，也索引不重复的工具错误。升级搜索索引 schema，让已有索引重建并包含修正后的内容 (#571)。

### 变更

- 更新 Rust 依赖、rusqlite、Python 开发工具、web 运行时依赖、Playwright 和 GitHub Release action；对齐 Astro 运行时依赖，并更新已改名的 ty lint 规则 (#572–#577)。

## [1.2.9] - 2026-11-11

### 变更

- 重新设计会话阅读器：会话按天分组，连续的纯工具消息折叠显示，顶栏显示位置、命中数和随上下文变化的按键提示。从列表底部向上移动时，选中项不再停留在最后一行。导航停止后才加载会话正文，并且只对可见消息折行，长会话不再拖慢列表 (#566)。
- collect 按 Updated 时间窗口发现会话，`updated_at` 早于起始日期的会话不再读取 (#567)。
- 关闭 SQLite 内存分配统计，避免并行读取会话时争用全局锁；sdist 携带 cargo 配置，从 sdist 构建的 wheel 保留该设置。不含标签的文本跳过标签匹配，Codex 压缩 rollout 扫描提前剪除记录 (#567)。
- 在非 collect 模式下使用 collect 专用参数时给出警告，不再静默忽略 (#568)。
- collect 的会话归并改为每个会话一个显式状态 (#568)。
- 落地页 Agent 图标更新为上游当前的产品标识 (#559)。
- 在 `AGENTS.md` 中写明产品原则和代码中看不出的约束 (#558)。
- 更新 Rust 依赖、maturin、ty、web 运行时依赖和 GitHub Actions (#560, #562–#565)。

### 问题修复

- Codex：助手消息关闭已提出的计划后，紧随的用户回复被当作计划反馈吞掉；现在保留为普通消息 (#568)。
- Claude Code：`created_at` 取自第一条带时间的记录。首行没有时间戳（如 mode 记录）时，原先回退到文件修改时间，并让 `updated_at` 晚于最后一条记录 (#567)。
- 配置文件不是合法 TOML 时，`--config view` 报错并以退出码 1 结束，不再以退出码 0 显示默认值 (#568)。
- 阅读器的部分结果标记固定显示在顶栏，不再在第一次切换选中项时消失 (#568)。
- 交互模式下已生效的 `agents://` 查询 URI 不再被报告为已忽略 (#568)。
- 查询指定的 Provider 无法读取且没有其他匹配时，文本 `--list` 和 `--stats` 与 `--json` 一样以退出码 1 结束 (#568)。
- 交互模式下无效的 `--format` 作为用法错误以退出码 2 结束，不再是退出码 1 的意外错误 (#568)。

## [1.2.8] - 2026-11-06

### 变更

- Codex 从父会话提到的 thread id，或在其 `spawn_agent`、`spawn_agents_on_csv` 调用期间创建的线程查找子 Agent，不再解码每个 rollout 的头部。约 4.5k 个压缩 rollout 时，这个索引在每次导出和搜索签名中耗时约 16 秒。父会话没有引用的子 Agent（如 guardian 审批）不再合并进父会话，缓存和搜索签名只检查父会话 rollout (#556)。
- 会话阅读器的帮助和输入编辑改为一个互斥的浮层状态 (#555)。
- 只保留守护产品规则和发布假设的测试，移除重复的 lint 与 check recipe (#554)。

## [1.2.7] - 2026-11-03

### 变更

- AI collect 的分块摘要与会话合并批次共用一个以 `summary_concurrency` 为上限的任务池，同一层级的分组合并批次和最终报告各部分并发请求，长会话不再让其他 worker 空闲 (#552)。
- 搜索并行读取回退候选会话并定位命中位置 (#551)。
- 落地页字体子集化为预加载的 core 文件和按需下载的扩展文件，每页预加载字体从 97,920 B 降至 53,408 B (#542)。
- 移除落地页中重复的标签和文案 (#535)。
- 修正 README、npm README 和 Provider 文档中与代码及 CLI 契约不一致的内容 (#541)。
- 每个操作系统只构建一次发布二进制并用于 CLI 契约测试；PR 跳过无关 job，由单一 `CI OK` 检查汇总；发布时同时等待各原生 npm 包可下载 (#547)。
- 新增顺序 I/O 基准测试 (#550)。
- 更新 Rust 依赖、rusqlite、Python 开发工具、Astro、web 运行时依赖和 GitHub Actions (#536–#540, #543–#546)。

## [1.2.6] - 2026-10-21

### 问题修复

- 更新内置的 `webpki-roots` 和 `rustls-webpki`，AI collect 的 HTTPS 请求不再信任 emSign ECC Root CA - G3；该根证书下的 eMudhra 中间 CA 私钥已泄露 (#533)。

### 变更

- 与冻结的 Python 0.15.9 对照的 CLI 差分测试改为默认 Rust 契约测试，断言输出、退出码和数据源未改写；移除差分测试配置 (#531)。
- 拆分 CLI 命令分发、collect 和 URI 等较长 workflow，重命名 browse workflow 模块，并折行超过 100 列的代码 (#530, #532)。
- 所有模块目录统一使用 `mod.rs`，并在 workspace 级别禁止 `clippy::self_named_module_files` (#530)。
- 精简 `AGENTS.md`，只保留约束和文档路由；落地页说明移至 `web/README.md` (#529)。
- 更新 Rust 依赖、Python 开发工具、Astro、Base UI 和 Playwright (#525–#528)。

## [1.2.5] - 2026-10-17

### 新增功能

- 支持读取 Kimi-Code、Qoder、Qoder CN、oh-my-pi、Grok、Gemini CLI、Antigravity CLI、Droid 和 DSH 会话，数据源位置与读取规则与 CodeSesh 一致 (#516–#522)。
- 原始导出解码 `.zst` 和 `.zstd` 数据源的全部完整帧，跳过仍在写入的帧 (#522)。

### 问题修复

- Cursor、Pi、Cherry Studio 和 MiniMax 支持 CodeSesh 的数据源变量与默认位置；路径变量会去除首尾空白并展开；除 MiniMax Code 外，会话正文移除 `system-reminder` 和斜杠命令包装标签 (#507)。
- Claude Code：子代理会话单独列出，并由父会话的工具调用关联；保留 TodoWrite 调用和工具结果中的图片；每个 API 请求的用量只统计一次；跳过没有可见消息的会话 (#510)。
- Codex：读取归档目录和 `.jsonl.zst` rollout；内置工具和 code-mode 调用使用 Codex 工具名称；移除注入的上下文；token 增量、远程压缩和子代理用量各只统计一次 (#515)。
- Cursor：按 composer id 区分会话，旧的 `cursor://<requestid>` URI 仍可解析；读取 composer 列出的子代理对话；工作目录取自列出该 composer 的 workspace (#513)。
- OpenCode 与 ZCode：遵循 V1 到 V2 的迁移游标；转换计划、图片和附件片段；跳过子代理与孤立子会话；统计缓存和推理 token (#512)。
- Kimi：发现 `state.json` 会话；读取 `StatusUpdate` 中的 token 用量，包括子代理 wire；合并多段用户文本；保留缺少 `type` 的 context 工具调用 (#508)。
- Pi：只导出当前活动分支，标题、消息数和用量均取自该分支 (#509)。
- MiniMax：列出子会话和非空会话，并读取事件标签、工具和每轮用量 (#514)。
- DeepChat 与 Cherry Studio：跳过空记录、循环记录和已删除记录；会话引用、附件和压缩摘要保留为文本；读取 token 用量与费用 (#511)。
- 按更新时间筛选时跳过窗口开始前修改的文件，`--list -d 1` 不再解码全部 Codex 压缩 rollout (#523)。
- 阅读器缓存按序列化后的会话数据限制在 128 MiB 内；搜索索引更新的会话并发读取数不超过 CPU 数，批次文本达到 64 MiB 时提前提交 (#505, #506)。

### 变更

- 移除过时的 Codex 和 OpenCode 差分用例，改用 Rust 行为契约 (#512, #515)。

## [1.2.4] - 2026-10-15

### 新增功能

- AI collect 支持通过 `[ai].reasoning` 配置推理模式，并通过 `[ai.extra_body]` 深度合并厂商专用请求参数；编辑配置时保留这些设置 (#502)。

### 问题修复

- OpenAI 兼容服务拒绝默认思考、温度或 token 上限参数时调整参数并重试，同时保留显式配置的请求选项；正确提取 Anthropic 思考块之后的文本回复 (#502)。

### 变更

- 使用 Forest 主题重新设计产品落地页，并更新网站和 GitHub 分享预览图片 (#503)。

## [1.2.3] - 2026-10-11

### 问题修复

- 未筛选列表和交互选择按更新时间排序，统计的天数窗口继续按创建时间计算 (#482, #500)。
- 导出、collect 和搜索索引写入检查覆盖所有 Provider 数据源，包括当前未选中的 Provider (#483)。
- 遇到不可读子目录时继续发现其他会话，并从大型 JSONL 文件恢复最后一条可解析记录 (#481, #493)。
- 保留 Kimi 字符串回复及 context、wire 输入中的全部文本片段；Codex 使用最新累计 token 快照，并在子代理通知到达时保留待确认计划 (#487, #488, #494, #498)。
- 跳过 Claude 索引中的异常摘要，保留工具结果的失败状态，拒绝读取已删除的旧版 SQLite 会话，并在检查存储前过滤不支持的 MiniMax 会话 (#479, #485, #490, #495)。
- 对大小写折叠不稳定的 Unicode 查询跳过 trigram 过滤，并在角色筛选搜索中包含工具状态 (#484, #492)。
- 在 context JSON 中报告部分读取状态，统一提示词交接对无日期正文的规则，并拒绝因 LLM token 上限而截断的最终报告和 URI 摘要 (#486, #489, #496)。
- 限制 JSON 诊断解析递归深度，拒绝 npm tar 中损坏的条目大小，并使原生制品校验路径不受脚本调用路径影响 (#477, #478, #480)。
- 修正落地页 JSON 演示，并在减少动态效果模式下展示全部 Provider (#491, #497)。

### 变更

- 移除过时的 Python 差分用例，按需补充 Rust 行为契约；明确历史对照版本仅用于比较，不再作为行为基准 (#476, #499)。
- 更新 GitHub Actions、Python 开发工具、Rust 依赖与 Astro 依赖 (#472–#475)。

## [1.2.2] - 2026-10-10

### 变更

- 改善大型会话在终端阅读器中的切换响应：定位搜索命中时跳过快照哈希，无查询时提前返回，并将排队的连续导航按键合并为一次选择变化 (#470)。

## [1.2.1] - 2026-10-08

### 问题修复

- collect 在按日期筛选的报告和提示词交接中排除缺少可靠活动时间的正文，不再将其报告为覆盖缺口或影响退出状态 (#462)。

### 变更

- 全文索引先排序命中结果再加载正文，未变化索引的最近发现时间改为每日刷新，减少排序和写入开销 (#463)。
- 导出和消息定位复用会话数据，批量导出通过 worker pool 写入，发现会话时仅保留后续记录中需要读取的字段 (#464–#466)。
- 减少渲染和 JSON 解析中的逐字符复制，生成搜索摘要时仅归一化命中证据窗口 (#467, #468)。
- 缩短 CI 关键路径，改善 Windows 构建磁盘使用，并显式关闭本地 LLM 测试连接 (#457–#461)。

## [1.2.0] - 2026-10-06

### 破坏性变更

- `--query` 关键词和 `agents://` 的 `q` 值改为按空白分隔的字面词匹配，要求每个词都出现，不再匹配一个连续短语 (#442)。
- 列表、搜索、浏览和交互模式的 `--days` 时间窗默认按会话更新时间筛选。使用 `--time-field created` 可保留按创建时间筛选的行为 (#444)。

### 新增功能

- 在终端阅读器中跨会话搜索、跳转命中消息、预览周边上下文，并导出带来源定位符和正文版本检查的选定片段 (#440)。
- 新增 `list`、`search`、`browse`、`export`、`read`、`collect` 等子命令别名，保留现有选项写法 (#441)。
- 阅读器支持用空格标记会话并批量导出；`--interactive` 在终端中打开阅读器，在管道中保留编号选择 (#443)。

### 问题修复

- collect 按正文的实际活动日期归属报告，拆分跨天会话，并为提示词交接应用相同的日期筛选 (#439)。
- 所有文件导出格式一致使用配置中的输出目录 (#444)。
- 继续复用已有的版本 3 搜索索引，包括 Python v0.15.9 创建的索引 (#450)。
- 保留 worker panic 后的停止信号，避免并行读取卡住 (#453)。

### 变更

- 复用只读 SQLite 连接，使用有界 worker pool 读取 collect 会话和发现会话文件，并减少文本归一化分配 (#449, #451, #452, #454)。
- 新建搜索索引不再重复存储归一化正文；trigram 搜索围绕高亮命中内容生成摘要片段 (#448, #455)。
- 重设计产品落地页，增加交互式 CLI 演示、安装方式选择、双语工作流指南和首次访问语言选择，改善抓取与转化跟踪；使用全局 Cloudflare CLI 部署静态资源 (#430, #434, #438, #446)。
- 历史 Python 差分检查改为手动启用，精简重复测试，使用 mise 管理开发工具，并按目标和架构整理项目文档 (#435–#437, #445, #447)。
- 更新 Python 开发工具和 Web 依赖 (#431–#433)。

## [1.1.1] - 2026-10-03

### 新增功能

- 新增 `--read` 分页读取，支持消息数与字符预算、角色和文本筛选、绑定正文版本的续读游标，以及面向外部 Agent 的 `--read-prompt` 读取说明 (#414)。
- 新增 `--head --json` 会话元数据与 `--providers --json` 能力输出，无需请求完整正文 (#417)。
- 支持将选定消息上下文导出为 JSON 或 Markdown，保留 Session URI、绑定正文版本的定位符、原始消息范围和部分来源诊断 (#418)。
- 为列表、搜索、浏览和交互选择新增 `--time-field updated`，用于查找最近活跃的会话；默认仍按创建时间筛选 (#419)。

### 问题修复

- collect 通过有界分块处理全部符合条件的对话正文，取消每会话截断；部分报告明确列出遗漏会话，过大的模型输入明确失败 (#415)。
- collect 交接提示词改用分页读取，要求续读至 `has_more=false`，覆盖长消息片段并检查正文版本 (#416)。

### 变更

- 搜索在渲染前筛选作用域，跳过未变化的全文索引写入；流式计算正文版本哈希，避免额外缓存完整序列化正文 (#422–#424)。
- 复用终端阅读器的布局与搜索结果，增量合并 Claude Code 和 Codex 的 assistant 消息 (#425, #426)。
- 记录合成数据性能测量，包括读取并发批次对比；测量后保持原有批次大小 (#422–#427)。
- 明确开发者与 Agent 的上手流程、CLI 兼容性和落地页使用场景；将 macOS ARM64 制品 runner 迁移至 macOS 15 (#420, #421, #428)。

## [1.1.0] - 2026-09-30

### 新增功能

- 新增只读终端会话阅读器 `--browse`，支持查询筛选、自适应列表与正文面板、会话内搜索、工具详情、通过 OSC 52 请求复制 URI，以及会话导出 (#412)。
- 为列表、搜索、统计和消息上下文新增 `--json` 输出，使用带版本的统一结构，保留部分结果诊断，并以 null 表示未知元数据 (#410, #411)。
- 新增 `--search --locate` 消息定位符，以及 URI `--message` 上下文窗口；通过 `--before` / `--after` 设置范围，会话正文变化后拒绝过期定位符 (#411)。

### 变更

- 从已验证的发布二进制生成带校验的 shell 安装器、Homebrew 和 Scoop 附件，并在发布后同步安装渠道；同一批渠道也已补充到现有 v1.0.0 Release (#409)。
- 通过构建缓存、按实测耗时分配 CLI 测试和耗时报告缩短 Rust CI 运行时间，保持固定的 Python 0.15.9 差分参考不变 (#405)。
- 更新 Astro、其 React 集成和 Wrangler (#406–#408)。

## [1.0.0] - 2026-09-25

### 分发更新 — 2026-09-28

- 为现有 v1.0.0 二进制增加带校验的 shell 安装器、Homebrew Formula 和 Scoop 清单，不发布新版本、不重新构建制品。
- 在英、中、日三语落地页增加原生安装命令和平台要求。

### 破坏性变更

- 使用原生 Rust CLI 替换 Python 分发。wheel 不再包含 Python 导入 API 或 `python -m agent_dump`；现有 API 使用方需要迁移到 CLI 子进程和 JSON 导出，或固定 `agent-dump==0.15.9` (#396)。

### 变更

- 保留全部十个 Provider 的会话导出、查询、全文搜索、统计、collect 和提示词交接工作流，交互选择改用 Ratatui (#396)。
- pip wheel 与 npm 平台包共用原生二进制，并验证 macOS arm64/x64、Linux x64（glibc 2.17+）和 Windows x64 的安装路径 (#396)。
- 将 Rust workspace 拆分为 CLI 与 core，冻结 Python 0.15.9 作为隔离差分参考，使用合成会话数据验证行为 (#396)。
- 改善启动与工作流性能：配对合成基准中，版本命令启动由 141.53 降至 5.09 ms，批量 JSON 导出由 905.94 降至 367.69 ms；方法与限制见[基准报告](https://github.com/xingkaixin/agent-dump/blob/24f826403f7160ba7330d8ed5ec5df538eb2237b/docs/benchmarks/rust-p6.md) (#396)。
- 更新 Rust 依赖、Python 开发工具、React 和 Wrangler (#397–#403)。

## [0.15.9] - 2026-09-24

### 新增功能

- 支持 OpenCode 2.x 的 `session_v2` / `session_message` 存储，接入现有列表、查询、搜索、统计、collect 和 `opencode://` 导出工作流；同 ID 优先读取 V2，保留旧版独有会话，按序解析消息并保留推理、工具状态与附件元数据 (#394)
- 支持通过 `OPENCODE_DB` 选择自定义或 channel 数据库；显式指定的路径缺失时直接报告，不回退到其他数据源 (#394)

### 变更

- 各平台默认按 OpenCode 的 XDG 数据位置发现数据库，保留旧 Windows 路径和本地开发路径回退；使旧搜索索引失效以使用更新后的消息解析结果 (#394)
- 在中英文 README 和 Agent recipes 中补充 OpenCode 2.x 兼容性、数据库选择、collect 边界及标准化 raw 导出说明 (#394)，并同步补充 npm 使用示例

## [0.15.8] - 2026-09-21

### 新增功能

- 新增只读 MiniMax Code Provider，读取当前 CLI 已迁移的 SQLite 展示消息，通过 `minimax://` URI 支持列表、查询、搜索、统计、collect 及 print / JSON / Markdown 导出；包含可见对话、子任务与归档会话，排除隐藏和内部会话 (#388)

### 问题修复

- 落地页的长安装命令在窄屏下自动换行，并保持复制按钮可用 (#392)

### 变更

- 升级 Python 开发与打包工具、React 及其类型定义和 Wrangler (#389–#391)

## [0.15.7] - 2026-09-19

### 新增功能

- 新增只读 DeepChat Provider，支持当前未加密 `agent.db` 中的已保存会话，包括已迁移历史、ACP 会话和子会话；可通过 `deepchat://` URI 使用列表、查询、搜索、统计、collect 及 print / JSON / Markdown 导出 (#384)
- 新增只读 Cherry Studio 2.x Provider，通过 `cherry://topic-<id>` 和 `cherry://session-<id>` URI 读取普通聊天与 Agent 会话；保留当前聊天分支、排除已删除记录，并兼容引入软删除前的数据库 (#385)
- 新增中英文 Codex 会话导出教程，涵盖安装、查找会话、Markdown / JSON 导出及会话缺失排查，并在落地页和 README 中提供入口 (#386)

## [0.15.6] - 2026-09-13

### 问题修复

- 在每会话 12,000 字符的提取预算内保留 collect 可见正文，并明确标记超出预算而省略的文本 (#370)
- 在 collect 报告、完成日志和交接元数据中保留会话发现与查询筛选读取失败记录；文件型 Provider 部分不可读时仍保留可用会话 (#371, #376)
- 在 collect 执行、dry-run 和提示词交接中一致应用 `-query` 筛选，并在扫描前拒绝无效查询 (#375)
- OpenCode 和 ZCode 直接从 Session 记录的 `source_path` 读取会话，无需预先扫描；源文件缺失时明确报错 (#372)
- SQLite head 元数据直接使用发现阶段 facts，不重新读取消息；缺少的事实保持未知 (#373)
- 源数据库或 WAL 变化时使 SQLite 正文缓存和搜索索引失效 (#374)
- URI 模式打印读取或渲染失败后继续执行文件导出；任一请求输出成功即返回成功退出码 (#377)

### 变更

- 通过字体与样式表预加载提示、首屏标题直接显示、延迟初始化 WebGL 改善落地页加载；离开视口或隐藏标签页时暂停 WebGL (#378)
- 更新 Python 开发工具、Web 依赖与 GitHub Actions，并移除冗余类型检查和类型转换 (#366–#369, #379–#382)

## [0.15.5] - 2026-09-05

### 新增功能

- **落地页全新体验与动态更新**
  - 落地页采用抽象 WebGL 会话聚合矩阵、动态激光检索光束与 universal protocol HUD 指示器，重塑视觉深度与动效质感 (#353)
  - 落地页新增多语言支持的“最新动态”更新流及发版指南规范文档 (#352)

### 问题修复

- **Provider 作用域预剪裁**
  - 在查询与维护工作流中执行会话发现前优先按指定的 provider 剪裁扫描范围，避免扫描无关 provider 并提供更精准的诊断反馈 (#357)
- **Collect 会话收集容错与局部结果保留**
  - 在批量收集会话时保留已成功读取导出的会话结果并记录部分失败原因，避免个别会话异常导致整体任务中断 (#356)
- **未知项目独立隔离归组**
  - 在 collect reduction 聚合中对缺少明确项目标识的会话进行独立分组隔离，避免将不同来源的未识别项目混为一组 (#355)

### 变更

- 在架构边界处重新导出结构化 LLM 传输层 (#362)
- 在 Pi provider 中直接复用共享强制转换逻辑 (#363)
- 移除 Cursor 中未使用的旧版输出解析代码 (#358)
- 将仅用于测试的辅助方法移出生产模块 (#361)
- 精简仓库 agent 引导与规范文档 (#354)
- 优化测试套件：清理虚假隔离覆盖、弱类型断言及图标依赖细节锁 (#359, #360, #364)

## [0.15.4] - 2026-09-01

### 新增功能

- **外部 Agent 提示词生成（Collect Handoff）**
  - `--collect` 模式新增 `--emit-prompt` 选项，直接输出结构化的外部 Agent 执行提示词、候选会话清单和只读读取命令，无需配置本地 LLM API 即可交由外部 AI Agent 独立完成会话收集与报告编写
  - `--emit-prompt` 支持通过 `--save` 指定最终生成的 Markdown 报告绝对路径
  - 支持通过 `--shortcut` 预设直接生成外部 Agent 提示词，实现一键任务交接
- **产品落地页背景视觉优化**
  - 为落地页不同区域（Hero、特性、演示等）定制细腻的终端网格与渐变背景质感，提升层次感与交互质感

### 问题修复

- **Collect 会话正文提取与结果边界**
  - 会话收集时仅提取可见的 user 与 assistant 对话正文，排除 system/developer 提示、reasoning、plan、工具调用及工具执行结果
  - 严格限定 PM 模式下的 outcomes 仅记录对话中已明确汇报的结果，不再从工具调用轨迹中过度推断任务完成状态
- **npm 发布流水线与可用性校验**
  - 在 npm 发布流水线中自动轮询并校验各平台原生包在 registry 的可下载性与 sha512 完整性，待所有原生包均就绪后再发布 CLI wrapper 包，杜绝因 registry 延迟同步导致的 404 安装失败
  - 增强发布流水线中 `npx` 与 `bunx` smoke test 的日志输出与排错能力


### 新增功能

- 产品落地页集成 Umami 访问统计

### 问题修复

- **搜索与查询正确性**
  - 隔离混合文本边界处的 CJK token，修复中文与英文字符/标点混排时的 FTS5 搜索索引分词与高亮匹配
  - 跨 provider 搜索时先完成所有参与 provider 的索引更新，再在统一的全局语料快照上检索并按相关度排序，确保相关度评分来自同一基准
  - 将耗时的正文解析移至 SQLite 写事务之外执行，缩短锁持有时间，避免高并发索引更新阻塞
  - 在应用 limit 限制前保持查询结果的时间倒序，确保返回最新匹配会话
  - 从注册表集中派生 provider 别名，并在 URI 查询中严格拒绝包含歧义或重复的查询参数
- **Collect 与 AI 摘要**
  - 在 collect reduction 中保留摘要归属信息（PM 模式按日期/项目，INSIGHT 模式保留单会话归属），并在输入超过 64,000 字符时提示缩小范围
  - 在摘要压缩与合并前保留会话事实元数据，防止关键信息在多层级压缩中丢失
  - 严格校验并规范化 LLM 返回的结构化响应（校验字段与字符串数组类型），拒绝畸形字段并触发纠错重试
  - 统一 collect 摘要请求上下文与 LLM 请求依赖注入，增强测试与调用边界隔离
  - 在 collect 与 dry-run 执行前严格校验 `exclude` 排除规则配置，当 TOML 损坏或排除规则非数组时显式拒绝执行，防止意外包含排除路径
- **Provider 容错与转录解析**
  - 兼容读取 transcript 中的旧版工具调用参数（支持 OpenCode、Claude Code 等格式），确保导出与搜索不遗漏工具调用内容
  - 正确识别并保留 Codex transcript 中的用户上下文讨论内容，避免被消息过滤器误过滤
  - 隔离 Claude Code project 索引中的畸形条目并输出结构化诊断，避免影响其余有效会话的发现与读取
  - 监控 Cursor SQLite 数据库与其 WAL 变更以保守失效会话缓存，复用统一标题格式化逻辑并移除测试专用别名
  - 允许 SQLite provider 发现缺失的数据库时进行安全重试
- **导出、会话与诊断**
  - 单次会话导出在 print、JSON 与 Markdown 等多格式间共享同一份读取快照，避免源文件在导出期间变化导致内容不一致
  - 使用 lease 机制有界保留批量 Markdown 导出中的 payload 内存，避免大规模导出时内存持续累积
  - 在会话重命名或元数据更新时正确失效已缓存的标题与事实信息
  - 在 query、collect 与 URI 完整会话读取过程中完整保留并透传诊断上下文，捕获可恢复的解析警告
  - 在 URI 模式下隔离可选的摘要生成失败，确保基础会话内容正常输出
  - 集中化管理 `--output` 输出策略与工作流输出目录映射
- **配置、国际化与 npm 包装器**
  - 改进损坏 TOML 配置文件的恢复策略，尽可能保留原有非破坏性配置值，并严格区分配置解析失败与默认配置
  - 搜索根路径和位置完全从 Provider 自身声明派生，消除硬编码路径
  - 遵循 POSIX locale 环境变量优先级（`LC_ALL` > `LC_MESSAGES` > `LANG`）
  - 细化 npm 运行时缺失原生二进制时的错误分类（系统不支持、文件损坏、权限等），并优化打包 tarball 定位与二进制路径解析

### 性能

- 将搜索索引的正文解析移出 SQLite 事务，显著降低并发读写冲突与锁等待
- 批量 Markdown 导出改用有界 payload lease 机制，使内存占用随 worker 并发量而非会话总数增长

### 变更

- 升级开发与构建工具链：升级 `ty` 至 0.0.74、`astro` 至 7.2.7、`wrangler` 至 4.126.0、`@types/react-dom` 至 19.2.5
- 移除生产代码中遗留的测试辅助函数与测试专用存储别名

## [0.15.2] - 2026-08-24

### 新增功能

- 新增日文产品落地页，提供本地化的导航、元数据、安装说明、能力介绍与常见问题

### 问题修复

- **CLI 与查询正确性**
  - 支持使用 `=` 的短选项，拒绝非法日期范围、非正数或溢出的查询 limit 以及显式空格式，并在忽略低优先级显式模式时输出告警
  - 保留结构化 `path:` / `cwd:` 值中带引号或转义的空格，使 collect 查询 URI 始终归属 collect 模式，并在最终全局 limit 前应用 provider/session 范围
  - 在支持的平台上保持规范化 Unicode 大小写不敏感匹配，以及本地日历和时区规则
- **搜索索引一致性**
  - 只索引 provider 标准化后的会话文本，以精确 freshness signature 跟踪所有 provider 自有变更源，并防止窄搜索窗口淘汰较宽窗口已索引的历史
  - 刷新失败时移除过期可搜索内容，自动清理 30 天未再发现的会话，并在单个会话或 FTS5 操作失败时输出结构化诊断后继续
- **Provider 容错**
  - 跳过非法 UTF-8 JSONL 记录与尚未写完的活动尾记录，且不隐藏前后已提交记录；重试稍后才出现的文件型 provider 根目录，并阻止直接定位候选路径越出会话根目录
  - 按字面量匹配 Cursor request ID，每次操作刷新 provider 元数据，规范化 Kimi 会话身份和逻辑消息数，将不完整的 OpenCode 消息数报告为 unknown，并兼容较旧的 SQLite
- **导出与配置**
  - 在 URI 与交互工作流中统一校验 provider 格式能力，拒绝含糊的导出结果，避免文件名冲突，并原子写入 raw 副本与生成的摘要
  - 配置编辑时保留 TOML 注释、空白与字段顺序；拒绝有损重写旧版非法 TOML；隐藏重定向场景下的密钥输入；保持私有文件与日志目录仅所有者可访问
- **Collect 与诊断**
  - 隔离不可读会话和 provider 告警，使其余正常任务继续；净化远端错误响应体，分类输出失败，并报告私有诊断日志写入失败
  - 将诊断回调限制在当前操作内，在文件会话变化时使缓存失效，并刷新保留缓存的元数据，避免请求间泄漏过期事实
- **npm、发布与落地页可靠性**
  - 获取原生包时保留 npm scoped registry、认证、代理与 CA 配置，同时继续执行 checksum 校验和有界解压
  - 让发布重试基于制品内容判断，发布前校验所有原生二进制、wheel、npm tarball 与已有 release asset，并让 release workflow 在创建资产前保持只读权限
  - 剪贴板写入失败时不再误报成功，并替换存在漏洞的落地页图标工具链

### 性能

- 限制待处理的文件解析、collect 会话读取与摘要请求，使内存随配置的并发量而非全部历史增长
- 优先使用持久化搜索索引，以与 limit 成比例的内存流式读取有限结果，并复用查询匹配证据
- 在读取 transcript 前剪枝旧 Kimi 元数据，批量读取 Cursor bubble 元数据，并复用 OpenCode 发现事实
- 每次操作只发现各 provider 一次，并让 scanner、provider、search 与 collect 共用一套有界调度机制

### 变更

- 将 CLI、collect、provider transcript、配置、诊断、导出与本地化职责拆分为聚焦的 typed module，同时保持公开 API 与默认 CLI 行为兼容
- 将 npm 原生包获取委托给用户的 npm client，使 npm、pnpm、Bun 与 npx 入口一致遵循标准 registry 配置
- 新增 `tomlkit` 以保留配置文档，新增 `tzlocal` 以发现各平台本地时区，并更新经过审查的 Python 与落地页工具链
- 集中维护原生目标元数据，并让重复执行 PyPI、npm 与 GitHub 发布时仅跳过字节完全一致的制品

## [0.15.1] - 2026-08-16

### 问题修复

- 将 OpenCode raw 导出的 `total_cost` 累加器声明为浮点数，使无成本数据的会话与有成本数据的会话输出相同的数值类型

### 变更

- 将经过审查的 PEP 517 构建闭包升级到 `hatchling` 1.32.0，固定的类型检查器升级到 `ty` 0.0.70
- 将 CI 与 release 工作流升级到 `astral-sh/setup-uv` v10
- 将落地页运行时升级到 `astro` 7.2.1 与 `motion` 13.1.0

## [0.15.0] - 2026-08-13

### 问题修复

- **安全与输出边界**
  - 确保新建的 JSON、raw 与 Markdown 导出目录和文件均仅所有者可访问，包括 OpenCode 与 ZCode raw 导出，且不修改用户已有目录的权限
  - 将 collect 和 URI 摘要的所有输入、中间摘要、重试预览与聚合结果放入带类型和来源的 JSON 信封，并始终使用固定 system 规则
  - 净化所有终端输出入口中的不可信动态字段，覆盖 scanner、config、selector、maintenance、search、export、collect 与 URI 工作流
- **搜索与查询正确性**
  - 让 Provider 快路径、FTS5 与进程内回退共用同一套字面匹配模型：归一化 Query 短语、distinct Search term 的 AND 语义、跨字段命中、连续 CJK、转义 Unicode、字面操作符文本和稳定 limit
- **Provider 与统计容错**
  - 拒绝非有限值、溢出值及畸形外部 scalar 或消息，同时保留其余有效会话；JSONL 坏记录诊断仅保留精确总数和前五个样本
  - 在 list、head 与 stats 间保留消息数的 exact/unknown 完整度，不再把不完整发现结果显示为完整总数
- **Collect 可靠性**
  - 限制 LLM 成功与错误响应体大小，将超限响应判定为永久失败，仅重试已分类的传输故障，并分离传输重试与解析纠正次数
- **CLI 行为**
  - 保留 `-p`/`-page-size` 作为不生效的兼容参数，同时删除不可达的分页输入路径

### 性能

- 限制已完成 Session payload 的缓存数量，并在 Search/Collect 批量投影后释放完整数据，使内存随活动 worker 窗口而非全部 Session 历史增长
- role 查询在每个 Provider 找到稳定排序的 top-limit 证据后停止，不再继续解析其余 Session
- file-backed `--head` 复用有界发现事实，不再重读完整 transcript，使读取保持 O(1)

### 变更

- 将每次 CLI 请求一次性归一化为 typed operation，使 Query、URI、默认值、校验与 workflow 分发共享同一组事实
- 本地、CI 与 release 构建共用一份经过审查且带 hash 的 PEP 517 依赖闭包，并取消已被后续提交取代的 CI run

## [0.14.0] - 2026-07-30

### 问题修复

- **安全与本地数据隐私**
  - 使用带类型的 JSON 信封和固定 system 规则，将不可信会话内容及中间摘要与 collect、URI 摘要指令隔离
  - 净化剩余动态终端字段，包括 selector 标签、诊断信息、provider 警告、collect 错误和生成的报告文本
  - JSON、raw、Markdown 与 collect 输出使用仅所有者可访问的文件权限，且不修改用户源文件或已有输出目录权限
- **Provider 正确性与容错**
  - 只依赖只读 global store 发现 Cursor，不再要求无关的 workspace storage；先按日期过滤 composer 再聚合 bubble，并将无时区时间戳按 UTC 解释
  - 保留首条 JSONL 记录超过有界扫描窗口的 Codex 与 Claude Code 会话
  - 跳过根节点不是对象的畸形 JSONL 记录与非法数值字段，不再因此丢失其余可读会话
  - 正确累计 Claude Code token 总量，并在 Kimi 导出中报告真实工作目录
  - 配置编辑时保留带引号的点号 TOML table 名称和空 table
- **npm 安装可靠性**
  - 为 registry 与 tarball 下载增加大小、空闲时间和总时长限制，并限制解压后大小
  - 原子安装校验后的原生二进制；已有二进制 checksum 无效时自动修复

### 性能

- 通过稳定 row ID 删除 FTS 行，使搜索索引更新从逐会话扫描内容行改为线性增长
- 将安全的结果上限与稳定排序下推到 SQLite，避免宽泛的 top-N 搜索实例化全部匹配项
- 按 Claude Code project 缓存完整 session index（含未命中），并避免同名 project 目录之间的缓存冲突
- 在 bubble 聚合前应用 Cursor 日期窗口，使短时间窗扫描不再受已排除历史数据量支配

### 变更

- **npm 包最低要求提升到 Node.js 22**（原为 `>=18`）。Node 18 与 20 上游已 EOL，且从未被 CI 实际验证，
  旧范围承诺的是没人验证过的兼容性。CI 现在同时在最低支持 LTS（22）与发布 runtime（24）上运行
  npm wrapper 测试。
- 在首次发布前校验原生二进制、wheel 与打包后的 npm 制品
- 在 CI 中执行 Astro 落地页类型检查与生产构建，并严格使用已提交的 lockfile，不再隐式重新解析
- 统一标准化 transcript 的读取入口，同时保持 renderer、query、search 与 collect 各自现有的内容策略

## [0.13.0] - 2026-07-27

### 问题修复

- **CLI 退出码与导出结果**
  - 本机没有任何可用 provider 数据时，`--list` 改为退出码 `1`，使 `agent-dump --list && ...` 在无可列内容时失败
  - URI 与交互式导出统一 outcome 模型：每次尝试都保留路径与失败信息；交互式导出在全部请求输出失败时退出 `1`，同时保留部分成功结果
  - 在格式与 URI 校验之前，将显式/隐式操作归一化为不可变的 command plan
- **安全与本地数据卫生**
  - 输出到终端、Markdown 与文件名之前，净化不可信的会话文本
  - 工具自有派生会话文件与目录使用仅所有者可访问权限
  - 配置编辑不再丢弃未知的顶层键、section 或嵌套 table
- **搜索、查询与 collect 正确性**
  - FTS5 查询按字面量词构建（不解释 `AND`/`NEAR`/`*` 等操作符语法）；索引错误输出到 stderr 并提示 `--reindex`
  - 不再把内容提取失败的会话当作已成功索引
  - 查询过滤全程保留 role 匹配证据，使 `role:` snippet 只来自允许角色的消息
  - 校验 collect LLM endpoint，且仅对可重试失败重试
- **Provider 容错与会话事实**
  - 在所有会话读取路径隔离 provider 失败，单个损坏数据源不再中止其余 provider
  - 限制 Cursor subagent 展开以防引用环，并约束列表阶段的 per-session 工作量
  - 通过统一 session facts 边界派生工作目录、provider project、session source 与缓存失效来源
  - 将无时区 ISO-8601 时间戳按 UTC 解析，保证跨机器的排序与 `-days` 过滤一致

### 性能

- 记忆化 Kimi 工作目录哈希，并增加 session id 直接定位路径
- 去掉共享导出与过滤路径上多余的全量遍历
- JSON 导出走请求级会话缓存
- 修复搜索索引构建的平方复杂度，并限制峰值内存

### 变更

- 完成面向用户的 CLI 文案、诊断信息与 provider 下一步提示的 `en`/`zh` 本地化
- 将 provider 发现、并发列表/定位、排序与失败隔离集中到 `AgentScanner`
- URI 路径前缀与标识符标签改由 registry 注册数据驱动，不再在共享模块硬编码分支
- 将 collect 的摘要 payload 与进度/统计层拆到独立模块
- 产品落地页改用 Astro 重建（双语，版本号从 Python 包注入），并提升 Lighthouse 分数

### 测试

- 新增 CLI 端到端集成覆盖，以及可切换的英文 locale 路径测试
- 扩展安全净化、FTS 查询构造、配置文档保留、session facts、导出 outcome、退出码约定与时间工具的回归覆盖

## [0.12.0] - 2026-07-18

### 新增功能

- **Provider 能力发现**
  - 新增 `--providers` 及其别名 `--capabilities`，无需扫描会话即可查看已注册的 URI scheme、支持的导出格式、关键词快路径和本地搜索根路径状态
- **Collect 相对日期窗口**
  - collect 模式新增显式 `-days N` 支持，日期优先级为 `-since/-until`，其次为显式 `-days`，最后保持原有的当天默认范围

### 问题修复

- **导出与凭据安全**
  - 将不可信的 session ID 规范为单个文件名组件，并拒绝越出所选输出目录的 JSON、raw 或 Markdown 导出路径
  - API 凭据仅在同源重定向时保留，collect 请求使用非 HTTPS base URL 时输出警告
  - 创建和覆盖包含凭据的配置文件时，在整个写入过程中保持仅所有者可访问权限
- **Provider 容错与消息完整性**
  - 隔离 provider 扫描失败，单个损坏数据源不再中止其他正常 provider 的发现
  - 按到达顺序保留 Kimi 重复的 tool output，不再用同一 tool call 的后续记录覆盖早期记录

### 性能

- 并行解析独立的 collect session 和搜索索引输入，同时保持确定性结果顺序
- 在索引、query 过滤和 collect 之间缓存已解析的 session 数据，合并并发读取，并根据 session 更新信号失效

### 变更

- 统一 Codex、Claude Code、Pi 和 Kimi 的标准化消息组装逻辑，同时保持 provider 特定输出契约
- 将 Codex patch 解析和消息增强拆分到聚焦的内部模块
- 在本地构建与发布 CI 共用的锁定 packaging 依赖组中固定原生打包工具链

### 测试

- 扩展共享 provider 契约，并增加导出边界、凭据、过滤、URI 摘要、国际化、collect、搜索与 scanner 故障隔离的回归覆盖

## [0.11.2] - 2026-07-12

### 问题修复

- **配置文件安全与解析**
  - 使用 `tomllib`（Python 3.10 使用 `tomli`）解析有效 TOML 配置，同时保留对历史非法配置文件的回退处理
  - 写入配置值时正确转义引号、反斜杠和 `#` 字符
  - 将配置文件权限限制为 `0600`，因为其中可能包含 API key

- **Provider 与导出健壮性**
  - 将 provider 解析 warning 输出到 stderr，避免 URI/会话内容重定向到文件时混入诊断信息
  - 导出 OpenCode 会话时跳过损坏的 message/part 行，避免单条坏数据导致整个会话失败
  - Cursor 会话使用可靠的时间戳回退，不再把无法解析的时间伪装成当前时间
  - 当接口拒绝不支持的 `enable_thinking` 参数时，自动移除该参数重试 OpenAI 请求
  - collect 中单个会话摘要失败时保留其他成功结果，并对最终摘要请求重试一次

### 性能

- 存储支持时直接解析 provider 会话 URI，避免扫描大量历史会话
- 解析 JSONL 前按文件修改时间剪枝旧文件
- Cursor SQLite 查询改用索引键范围，SQLite provider 的关键词过滤下沉到 provider 内部
- 搜索索引按 provider 和 session 标识记录状态，并自动重建旧 schema 索引
- 通过 `FileSessionAgent` 复用文件型 provider 的扫描、文件名定位、mtime 剪枝和并行解析逻辑

### 变更

- 由 provider 声明不支持的 URI 导出格式，shared CLI 不再硬编码 provider 名称
- 首次搜索需要索引至少 10 个会话时，在 stderr 输出进度提示
- 简化 workflow 依赖注入，仅暴露真实运行时 seam，让稳定协作者保留在各自模块内部

### 测试

- 扩展配置解析与权限、provider 定位与导出、collect 容错、搜索索引和 CLI workflow 的回归测试

## [0.11.1] - 2026-06-25

### 问题修复

- **Collect 结构化摘要合并**
  - 结构化 LLM 响应中存在额外尾随文本或对象时，只解析第一个 JSON object，避免可用摘要被误判为非法
  - session 级或 group 级 LLM 合并重试后仍返回非法 JSON 时，回退到确定性的本地 payload 合并，避免整个 collect 运行失败
  - 将 OpenAI 结构化摘要响应限制为 4096 tokens，降低过长 completion 产生非法合并输出的概率

### 诊断

- 记录非法结构化响应的字符数、头部预览和尾部预览，便于排查 collect 解析失败

## [0.11.0] - 2026-06-23

### 新增功能

- **ZCode provider 支持**
  - 新增 `ZCodeAgent`，支持读取 macOS 与 Windows 默认数据库路径中的 ZCode SQLite 会话
  - 新增 `zcode://<session_id>` URI，可用于直接打印、JSON/Markdown/raw 导出、列表/交互流程、query 过滤、搜索、统计与 collect
  - 将 ZCode 加入 provider registry、路径诊断、顶层公开 API 导出、README 与 skill recipes

- **双语网页落地页**
  - 新增英文 `/` 与简体中文 `/zh/` 落地页的构建时预渲染
  - 为静态落地页新增本地化 metadata、`hreflang` alternate、结构化数据、sitemap 条目与 Open Graph 图片

### 变更

- **发布与网页构建流程**
  - 新增 `just build-web`，并让网页部署前自动重建预渲染落地页
  - 更新 npm 版本同步检查，确保提交的落地页与 `web/i18n.mjs` 和 Python 版本源保持一致

### 测试

- 新增 ZCode provider、contract、scanner、query、CLI 与公开 API 回归测试
- 新增 npm 测试，覆盖 package 版本对齐与落地页生成结果过期检测

## [0.10.3] - 2026-06-14

### 变更

- **SQLite 查询性能**
  - Cursor 列表读取会话时复用已加载的 bubble rows 来解析 request ID，避免每个 composer 重复查询 SQLite
  - 搜索索引清理 FTS 记录时改为按 session 或 agent 直接删除，不再先查询 row ID 再逐行删除

### 测试

- 增加 Cursor 会话列表查询次数的回归测试
- 增加搜索索引清理每个 FTS 表只执行一次删除的回归测试

## [0.10.2] - 2026-06-13

### 问题修复

- **Collect 结构化摘要**
  - 结构化摘要返回非法 JSON 时，retry 会带上解析错误和无效响应预览，而不是重复同一个 prompt
  - 收紧 collect 摘要 prompt，要求 JSON 字符串中的英文双引号必须转义，或改用中文引号

### 测试

- 增加未转义英文双引号导致 JSON 损坏的回归测试
- 将时区敏感的 collect query 测试固定到 UTC，避免本地跨日时失败

## [0.10.1] - 2026-06-08

### 问题修复

- **Collect 事件提取**
  - 构建 collect 摘要时忽略 tool role 消息和 tool part，避免原始工具输出占据摘要上下文
  - 当会话只包含工具事件时，回退使用传入的会话文本

## [0.10.0] - 2026-05-31

### 新增功能

- **Pi provider 支持**
  - 新增 `PiAgent`，支持读取 `PI_HOME/agent/sessions`、`~/.pi/agent/sessions` 与 `data/pi` 下的 Earendil Pi JSONL 会话
  - 新增 `pi://<session_id>` URI，可用于直接打印、JSON/Markdown/raw 导出、列表/交互流程、query 过滤、搜索、统计与 collect
  - 将 Pi 的 message entry、tool call、tool result、bash execution、compaction、branch summary、custom message 与 image part 转换为统一会话 schema
  - 导出消息中保留 Pi 树形结构元数据，例如 `entry_id`、`parent_id` 与 `entry_type`

### 变更

- **Provider 注册表与公开 API**
  - 在中央 provider registry 与路径诊断中注册 Pi
  - 将 `PiAgent` 加入顶层公开 API 导出和 provider 包导出
  - 更新 README、AGENTS 与 skill recipes，补充 Pi 路径、provider 名称、URI 示例与能力边界

### 测试

- 新增 Pi 单元测试，覆盖路径发现、可用性检查、元数据解析、entry 转换与 JSON 导出
- 扩展 provider contract、scanner、path 与公开 API 回归测试，覆盖 Pi

## [0.9.1] - 2026-05-24

### 变更

- **Collect 工具输出预览**
  - 压缩 collect 事件文本中的工具调用 state 与 output 预览，让 AI 摘要接收精简后的参数、状态和输出片段，而不是大段原始 payload
  - 缩短常见命令输出包装文本，降低 collect prompt 噪音，同时保留有用的执行上下文


### 问题修复

- **OpenCode 会话导出性能**
  - 按 message ID 批量查询 OpenCode `part` 记录，避免导出大量消息时重复执行逐消息数据库查询

- **按 provider 限定 URI 查找**
  - URI 会话查找现在会限定在解析出的 provider 内，避免不同 provider 中存在相同 session ID 时返回错误会话


## [0.9.0] - 2026-05-06

### 新增功能

- **Collect dry-run 预览**
  - 为 `--collect` 新增 `--dry-run`，执行扫描、查询过滤、chunk 规划和保存路径解析，并跳过 AI 请求与文件写入
  - 预览输出包含日期范围、provider 分布、session/chunk 数、配置并发数和输出路径

- **Insight collect 模式**
  - 新增 `--collect-mode insight`，用于作者洞察视角摘要，字段为 `scene`、`stuck`、`turning`
  - `pm` 仍作为默认 collect 模式，用于项目管理视角摘要

- **带证据的排序搜索结果**
  - `--search` 现在会为每条结果输出来源、更新时间、URI、匹配度和高亮命中片段
  - 基于搜索的 query 匹配会先保留排序，再应用全局 `limit:`

- **Cursor 顶层公开 API**
  - 将 `CursorAgent` 加入 `agent_dump.__all__` 顶层导出集合
  - 增加公开 API 可导入性的回归测试

### 变更

- **JSONL provider 扫描提速**
  - Codex 与 Claude Code 在列表和索引场景中改用有界 head/tail JSONL 元数据读取
  - JSONL session 文件解析改为并发执行，降低大历史记录下的扫描成本
  - 搜索索引新鲜度判断会纳入 Codex context/wire 等相关源文件

- **CLI workflow 模块化**
  - 将共享 CLI 行为提取到 `cli_shared.py`
  - 将 session、URI、collect、stats、reindex 流程拆到独立 workflow 模块，并补充对应测试

- **文档与网页落地页**
  - 同步 README、AGENTS 与 skill recipes，使其覆盖当前多 provider 架构
  - 为落地页新增 SEO metadata、结构化数据、robots.txt 与 sitemap.xml

### 问题修复

- **Provider 源文件缺失诊断**
  - OpenCode 与 Cursor 导出在底层源文件不可用时会输出结构化诊断
  - 增加 provider contract 测试，覆盖源文件缺失行为与 Cursor 导出边界

## [0.8.0] - 2026-04-19

### 新增功能

- **基于 SQLite FTS5 的本地全文会话搜索**
  - `--search <keyword>`: 跨会话标题、消息内容、reasoning 和 tool state 全文搜索
  - `--reindex`: 强制重建全文索引
  - 双分词器策略：`unicode61` 处理西文 + `trigram` 处理 CJK 与模糊匹配
  - CJK 预处理：在相邻 CJK 字符间插入空格，使 `unicode61` 能逐字分词
  - 基于源文件修改时间 (mtime) 的增量更新
  - FTS5 不可用时优雅回退到 O(n) 文件扫描

- **Query filter 集成**
  - 结构化查询与 scoped query 在索引可用时优先使用搜索索引
  - 索引过期或缺失时自动回退到文件扫描

### 变更

- **构建/测试**
  - 新增 `tests/test_search_index.py` 提供完整的回归测试覆盖
  - 更新 `test_query_filter.py` 以覆盖索引感知查询行为

## [0.7.0] - 2026-04-18

### 新增功能

- **新增 `--stats` 会话使用统计**
  - 新增 `--stats` 模式，按最近 N 天汇总展示会话使用统计
  - 统计维度包括：总会话数、总消息数、按 Agent 分组、按时间分组（今天/昨天/本周/本月/更早）
  - 支持 `-days` 参数调整统计时间范围

- **Scanner 并发扫描**
  - Agent 可用性检查与会话扫描改为并发执行，显著降低多 Agent 场景下的扫描耗时
  - URI 会话查找链路同步改为并发，减少单 URI 解析延迟

- **Kimi 项目路径解析**
  - Kimi agent 现在会读取 `kimi.json` 中的项目信息，将项目 hash 解析为真实 cwd 路径
  - 改善 Kimi 会话在 `--collect` 和 `--list` 中的路径展示与过滤准确性

### 改进

- **测试类型安全**
  - 移除冗余的 `# type: ignore` 注释，清理 scanner 并发测试中的类型抑制

### 变更

- **构建环境升级**
  - 发布流水线 Node.js 版本升级至 v24
  - npm 包发布启用 provenance，增强供应链可信度

- **开发配置**
  - 将 `.worktree` 加入 `.gitignore`

## [0.6.20] - 2026-04-12

### 新增功能

- **新增 `--head` 轻量会话元数据预览**
  - 新增专门的 `--head` URI 模式，可直接输出轻量级会话元数据，无需渲染完整会话内容，也不会导出文件
  - 为各 agent 补充统一的 metadata 提取钩子，可提取 model、message 数、cwd/项目路径、subtarget 等信息
  - 为 `--head` 与 `--format`、`--summary` 的组合约束补充 CLI 校验与回归测试

- **CLI 与 URI 查询能力增强**
  - 新增 `agents://<path>?q=<keyword>&providers=<names>` scoped query URI，使 list、interactive、collect 模式都支持按路径约束过滤
  - 新增结构化查询语法，支持 `provider:`、`role:`、`path:`、`limit:` 过滤条件，同时保持旧查询写法兼容
  - 为 scoped query 与结构化查询的解析、过滤行为补充测试覆盖

- **JSON/raw 导出的默认输出目录可配置**
  - 在 `config.toml` 中新增 `[export].output`，作为 JSON 与 raw 导出的默认输出目录
  - 输出目录优先级调整为 `--output` > config > `./sessions`；markdown 仍保持默认写入 `./sessions`，除非显式覆盖

### 变更

- **会话列表元数据改为更直接的轻量提取**
  - 为 session listing 新增轻量 summary fields 提取能力，CLI 与 selector 可在不完整加载会话的前提下展示更有价值的元数据
  - 对支持的 agent，在可获取时补充显示 message 数、model 等信息

- **会话标题兜底逻辑在不同 agent 间统一**
  - 将标题规范化与 fallback 决策提取到共享模块
  - Claude Code 与 Codex 现在统一采用 explicit → message → directory 的标题兜底链路，减少标题不稳定问题

- **错误诊断改为结构化且可执行**
  - 用结构化诊断替换过去不透明的失败提示，输出候选搜索根、失败原因以及下一步建议
  - 各 agent 现在会暴露可搜索根路径，CLI 报错时可以说明“检查了哪里”，而不只是简单报失败

### 问题修复

- **无效结构化查询的报错更清晰**
  - 调整无效查询的文案，并在 CLI 输出中加入明确的下一步指引

## [0.6.19] - 2026-04-10

### 新增功能

- **CLI 常用工作流快捷预设**
  - 新增快捷预设展开能力，可用更短的 preset 风格输入触发常见 CLI 工作流
  - 为预设解析与展开行为补充 config 与 CLI 测试覆盖

### 变更

- **Collect 进度输出加入工作量总览**
  - 在摘要执行前新增 collect 启动概览，展示 session 数、chunk 数、并发配置以及 agent 分布
  - 优化 collect 过程中的进度文案与上下文信息，并在 TTY 模式下先清理 spinner 再输出总览，避免显示打架

- **Query filter 避免冗余扫描 session data**
  - 当源文件本身已经可直接搜索时，query filter 现在会跳过兜底的 session data 搜索路径
  - 为这条过滤行为补充回归测试

## [0.6.18] - 2026-04-05

### 问题修复

- **移除 Cursor 空消息占位符**
  - 对仅包含空白字符、且没有 tool/plan/文本载荷的 Cursor assistant bubble，不再生成人为注入的 `[empty message]`
  - 修复后，JSON 导出与 `--format print` 都不会再出现这类并非原始会话内容的占位消息

### 变更

- **Cursor subagent 导出改为保留真实事件顺序**
  - Cursor subagent 调用现在会先以独立 tool 事件导出，时间戳保持为父会话中该调用真实发生的时刻，而不是把后续结果合并回同一条记录
  - subagent 的最终可见 assistant 输出会在其真实完成时间以独立消息追加，保留与父会话其他轮次消息的原始交错顺序
  - 在可获取时记录 subagent 的 `prompt`、`model`、`subagent_type` 与 `subagent_id`，同时继续忽略 subagent 内部的中间过程

## [0.6.17] - 2026-04-03

### 新增功能

- **CLI 版本参数**
  - 新增 `-v` / `--version`，可直接输出当前 `agent-dump` 版本并立即退出
  - 为新的版本输出路径补充 CLI 测试覆盖

### 变更

- **时间戳统一与本地时区显示**
  - 内部先将解析得到的 session 时间统一规范化为 UTC，再进行后续格式化与比较
  - CLI 列表与交互式选择中改为按用户本地时区显示会话时间
  - 为共享 agent 解析链路以及 selector/CLI 输出补充时区相关回归测试

## [0.6.16] - 2026-04-02

### 问题修复

- **JSON 导出现在会自动创建缺失的输出目录**
  - 为 Claude Code、Codex、Kimi 和 OpenCode 的 `export_session()` 补齐目标输出目录创建逻辑，再写入 JSON 文件
  - 修复 `agent-dump claude://... --format json --output <path>` 这类 URI 模式导出在 `<path>/<agent>` 目录尚不存在时直接失败的问题
  - 补充 agent 层与 CLI URI 导出层的回归测试，覆盖“输出目录原先不存在”的场景

## [0.6.15] - 2026-03-31

### 问题修复

- **npm wrapper 运行时二进制自恢复**
  - 当 `vendor/<target>/agent-dump` 缺失时，`@agent-dump/cli` 会在运行时自动补齐当前平台原生二进制，不再假设安装钩子一定已经把文件落盘
  - 修复 `bunx @agent-dump/cli` 首次运行时主包已安装但 vendored 二进制缺失而直接失败的问题

### CI

- **发布前校验 staged 二进制**
  - 为 npm 平台包新增发布阶段校验，若 staged 二进制缺失、为空文件，或被错误地 staged 成文本 stub，则直接阻止发布

## [0.6.14] - 2026-03-31

### 问题修复

- **Windows npm wrapper 安装稳定性**
  - 将 `@agent-dump/cli` 改为在 `npm`/`npx` 安装阶段把当前平台对应的原生二进制安装到主包内，不再依赖平台 `optionalDependencies`
  - 修复 Windows 上真实安装时 `npx @agent-dump/cli` 无法解析 `@agent-dump/cli-win32-x64/package.json` 的问题
  - 为 npm 原生二进制的发布与安装链路补充 checksum 生成与校验

## [0.6.13] - 2026-03-31

### 新增功能

- **Agent 注册表统一管理元数据**
  - 引入 `AgentRegistration` 数据类和 `AGENT_REGISTRATIONS` 元组，作为所有 agent 名称、工厂函数、URI scheme 和帮助文本的单一数据源
  - 使用注册表 helper 函数（`create_registered_agents`、`get_uri_scheme_map` 等）替代 CLI 中分散的 agent 初始化逻辑

### 变更

- **Collect 模块拆分重构**
  - 将 LLM HTTP 调用提取为独立的 `collect_llm` 模块（OpenAI/Anthropic 请求函数）
  - 将共享数据模型与常量提取为 `collect_models` 模块
  - 将流程编排逻辑提取为 `collect_workflow` 模块，通过 `CollectWorkflowDeps` 实现显式依赖注入
- **CLI 与渲染模块分离**
  - 将会话渲染与导出逻辑提取为 `rendering` 模块
  - 将 URI 解析与会话查找逻辑提取为 `uri_support` 模块
  - `cli.py` 委托给新模块，代码大幅精简

## [0.6.12] - 2026-03-26

### 新增功能

- **Collect 诊断日志与超时配置**
  - 为 collect 运行新增 append-only JSONL 诊断日志，默认写入配置目录下的日志路径
  - 在 collect 配置中新增 `summary_timeout_seconds`，可直接调整 LLM 摘要请求超时
  - 新增 `[logging]` 配置段，支持启用/禁用 collect 诊断日志并覆盖日志文件路径

## [0.6.11] - 2026-03-23

### 新增功能

- **CLI 与扫描器支持 Cursor agent**
  - 在 CLI 流程和会话扫描中将 `cursor` 作为一等 agent 接入
  - 在 README 中补充 Cursor 的使用说明
- **支持通过 request-id 风格 URI 获取 Cursor 会话**
  - URI 流程下可按 request-id 形式标识直接加载 Cursor 会话

### 变更

- **Cursor 会话解析质量优化**
  - 改进会话标题格式化，提升可读性
  - 优化 Cursor 会话中的消息提取与排序行为
- **Web 落地页展示优化**
  - 更新页面文案、结构与样式，使产品信息表达更清晰

### 问题修复

- **Cursor 会话可用性与顺序稳定性**
  - 精简会话可用性检查逻辑，减少列表/导出链路中的误判
  - 改进消息排序一致性，提升 Cursor 会话渲染/导出稳定性

## [0.6.10] - 2026-03-23

### 新增功能

- **Codex subagent 导出支持**
  - 在统一 JSON 导出中将 `spawn_agent` 识别为 `subagent` tool，并附带返回的 `subagent_id` / `nickname`
  - 将 `<subagent_notification>...</subagent_notification>` user payload 转换为带匹配 subagent 元数据的 assistant 消息
  - 在 `--format print` 中将 Codex subagent 调用与最终结果渲染为 `Assistant (nickname)` 消息
  - 仅在 JSON 导出中过滤 Codex 的 `wait_agent` tool part，不改变 raw 解析或其他格式行为

## [0.6.9] - 2026-03-22

### 新增功能

- **Collect 按 agent deny 过滤会话**
  - `--collect` 现支持从 `config.toml` 读取 `[agent.<name>].deny`
  - 当 session 的 `cwd`/项目目录命中 deny 路径，或位于该路径下时，会在 collect 阶段直接忽略
  - 过滤范围仅限 collect，不影响普通导出、`--list`、`--interactive` 或 URI 链路

### 文档

- 补充 `[agent.claudecode].deny` 的 collect 配置示例，并明确该配置只作用于 collect

## [0.6.8] - 2026-03-16

### 新增功能

- **Collect 结构化多阶段归约管线**
  - 将 collect 摘要从简单的"逐条 summary 再合并"重写为完整的多阶段管线：`scan_sessions → plan_chunks → summarize_chunks → merge_sessions → tree_reduction → render_final → write_output`
  - 使用固定 JSON schema（10 个结构化字段：topics、decisions、key_actions 等）对每个 chunk 生成摘要
  - 通过 tree reduction（GROUP_SIZE=8）逐层聚合所有 session 摘要
  - 新增 `--save` 选项，支持指定 collect 输出路径（目录或 `.md` 文件）
  - 为 OpenAI 和 Anthropic 请求禁用 thinking/reasoning，减少不必要的 token 开销
  - stderr 显示多阶段进度事件（scan_sessions、plan_chunks、summarize_chunks 等）

### 变更

- **Collect 摘要结构调整**
  - session summary 现使用结构化 JSON（10 个字段）替代自由文本 markdown
  - 输出文件名恢复为 `agent-dump-collect-YYYYMMDD-YYYYMMDD.md`（通过 `--save` 可自定义）

### 改进

- 扩展 collect 多阶段进度与 `--save` 路径解析的测试覆盖
- 改进测试类型安全，使用 typed Session 工厂替代 mock 对象

### 文档

- 更新 README/README_zh 中 `--collect` 的描述，补充多阶段管线说明与 `--save` 用法

### 依赖

- 升级 ruff 0.15.2 → 0.15.6、ty 0.0.18 → 0.0.23

### CI

- 新增 Cloudflare Pages 部署支持与 Analytics 追踪脚本（web 落地页基础设施，非 CLI 用户可见功能）

## [0.6.7] - 2026-03-10

### 变更

- **Collect 汇总链路**
  - `--collect` 现会先逐条总结每个 session，再基于这些 session summary 生成最终总结，避免单次 prompt 过长
  - 新增可配置的 `[collect].summary_concurrency`，用于控制单 session summary 的并发数
  - collect 运行期间会在 stderr 从 `0/N` 开始显示 session summary 进度，并在 AI 请求进行中持续更新加载状态
  - collect 输出文件名调整为 `agent-dump-collect-YYYYMMDD-YYYYMMDD.md`

## [0.6.6] - 2026-03-05


### 新增功能

- **Collect 汇总模式**
  - 新增 `--collect`，用于按时间范围收集会话打印内容并通过 AI 总结
  - 新增 `-since/--since` 与 `-until/--until` 日期参数（`YYYY-MM-DD` / `YYYYMMDD`）
  - 结果会输出到终端，并写入当前目录 `agent-dump-collect-YYYYMMDD.md`
- **配置管理模式**
  - 新增 `--config view|edit`，用于查看与交互式编辑 AI 配置
  - 新增跨平台配置路径解析：
    - macOS/Linux: `~/.config/agent-dump/config.toml`
    - Windows: `%APPDATA%/agent-dump/config.toml`
  - collect 执行前新增配置校验
- **URI summary 模式**
  - 新增 `--summary`，用于 URI 模式的 AI 总结
  - summary 生成要求 URI 模式且 `--format` 包含 `json`
  - 配置缺失/不完整或 AI 请求失败时降级为仅告警并继续导出

### 变更

- **AI 总结加载提示**
  - 在 `--summary` 与 `--collect` 流程中，AI 请求期间会在 stderr 显示 loading 提示

### 改进

- 扩展 collect 日期规则、collect 输出写入、config 流程和 CLI 模式分发的测试覆盖

### 文档

- 更新 `skills/agent-dump/SKILL.md` 与 recipes，补充安装入口与环境选择规则

### CI

- 在 release workflow 中增加原生二进制暂存步骤

## [0.6.5] - 2026-03-03

### 新增功能

- **官方 agent 数据路径发现**
  - 支持 `CODEX_HOME`、`CLAUDE_CONFIG_DIR` 与 `KIMI_SHARE_DIR`
  - OpenCode 现按 Unix 的 `XDG_DATA_HOME` 与 Windows 的 `LOCALAPPDATA` / `APPDATA` 发现数据目录
  - 继续保留 home 目录与本地 `data/` 开发数据的回退路径
- **npm 包装器与独立原生二进制分发**
  - 新增 `bunx @agent-dump/cli` 与 `npx @agent-dump/cli` 这类无需 Python 的运行入口
  - 为 macOS、Linux 和 Windows 发布平台特定二进制

### 变更

- **发布版本与分发流水线**
  - 将包版本元数据移动到 `src/agent_dump/__about__.py`，作为单一真源
  - 在发布构建时校验 Git tag 与包版本元数据的一致性
  - 改为统一的 GitHub release workflow，同时处理 PyPI 发布与原生二进制分发

### 改进

- 扩展路径解析、CLI 路径输出与版本一致性的回归测试覆盖
- 为打包后的二进制安装补充 smoke tests，并调整 PyInstaller 打包配置

## [0.6.4] - 2026-03-02

### 新增功能

- **Kimi 从原始会话文件提取总 token 数**
  - 从 `context.jsonl` 最后一条 `_usage.token_count` 记录导出 `stats.total_tokens`
  - 当 `context.jsonl` 不存在时，回退到 `wire.jsonl`
  - 继续保留从 wire usage 记录提取 `total_input_tokens` 与 `total_output_tokens` 的行为

## [0.6.3] - 2026-03-01

### 新增功能

- **多格式导出与 raw 原始会话输出**
  - `--format` 现已支持逗号分隔多值，例如 `json,markdown,raw`
  - 为所有 agent 增加 `raw` 导出能力
  - 保留 `md` 作为 `markdown` 的兼容别名
- **Codex plan 导出重建**
  - 将 assistant 的 `<proposed_plan>` 区块提取为结构化 `plan` part
  - 将后续 user 的批准或拒绝结果合并到 `approval_status` 与 `output`
  - 已消费的审批消息不再重复出现在导出会话中

### 变更

- **按模式区分格式行为**
  - URI 模式可组合 `print` 与文件导出，例如 `print,json`
  - 交互模式支持 `json`、`markdown`、`raw`，但拒绝 `print`
- **Codex skill 包装消息导出行为**
  - 在 JSON 导出中，将 `<skill><name>...</name></skill>` 形式的 user 包装消息转换为 assistant `tool=skill`
  - 非 JSON 的会话数据保持原样，文本渲染继续保留原始 payload

### 改进

- 扩展 Codex 关于 plan 审批处理与 skill 导出转换的回归测试覆盖

## [0.6.2] - 2026-02-28

### 问题修复

- **Codex 响应导出去重**
  - assistant 可见的 `reasoning` 与 `text` 只从 `response_item` 提取
  - 避免 `event_msg` 镜像记录导致的 thinking/commentary 重复导出

### 变更

- **Codex `apply_patch` 工具导出结构**
  - 将 `custom_tool_call(name=apply_patch)` 统一归一化为 `tool=patch`
  - 将 patch input 重建为 `state.arguments.content` 下按文件和操作组织的块列表
  - 文件编辑输出为 diff 文本，新增文件输出为最终文件内容，删除和纯移动输出为空内容
  - 保留原始 patch 文本用于兜底与调试，并继续按 `call_id` 回填工具输出

## [0.6.1] - 2026-02-28

### 新增功能

- **Kimi 解析器支持 `context.jsonl` 会话**
  - 支持 Kimi 较新的会话存储格式
  - 统一工具标题映射，并跳过噪音较大的 `SetTodoList` 工具记录

### 问题修复

- **Codex 导出重建逻辑**
  - 修正重建消息与工具调用时导出的时间戳
  - 改进 assistant/tool 分组逻辑，避免将工具调用挂到仅含 reasoning 的消息上
- **Claude Code 工具轨迹导出**
  - 清理导出会话中的工具轨迹内容
  - 在重建 assistant 状态时回填缺失的工具输出

### 改进

- 扩展 Kimi、Codex 和 Claude Code 会话解析的回归测试覆盖
- 将 `.uv-cache/` 添加到 `.gitignore`

## [0.6.0] - 2026-02-26

### 破坏性变更

- **筛选与分页参数的 CLI 语法调整**
  - `--days` -> `-days`（短别名 `-d`）
  - `--query` -> `-query`（短别名 `-q`）
  - `--page-size` -> `-page-size`（短别名 `-p`）
  - `--list`、`--interactive`、`--output` 仍保持双短横线风格

### 新增功能

- **国际化支持（英文/中文）**
  - 新增 `--lang {en,zh}` 参数，可强制指定 CLI 语言
  - 新增统一的翻译模块，用于管理用户可见文案
- **通过 `--format` 选择导出格式**
  - 支持 `json`、`md`、`print`
  - 新增会话 Markdown 导出能力

### 变更

- **不同模式的默认导出格式**
  - URI 模式默认 `print`
  - 交互/导出流程默认 `json`
- **Python 兼容性基线**
  - 调整代码以支持 Python `>=3.10`

### 改进

- **CI 自动化**
  - 新增 GitHub Actions 工作流，执行 lint、类型检查与测试
  - 扩展 CI Python 版本矩阵覆盖（3.10-3.14）

### 文档

- 更新 README/README_zh 中的 CLI 参数语法与格式用法示例
- 在 `skills/agent-dump/` 下新增 Skills 集成文档与 CLI recipes

## [0.5.0] - 2026-02-24

### 新增功能

- **跨 Agent 关键词查询 (`--query`)**
  - 支持 `keyword` 与 `agent1,agent2:keyword` 两种格式
  - 支持 agent 别名 `claude` -> `claudecode`
  - 支持按会话标题与内容进行关键词匹配，提升定位效率
- **支持 Codex URI 变体**：`codex://threads/<session_id>`
  - `codex://threads/<id>` 与 `codex://<id>` 现在等价

### 变更

- **列表模式输出行为** (`--list`)
  - 现在一次性输出全部匹配会话（不再出现分页提示）
  - `--page-size` 为兼容旧参数仍可传入，但在列表模式下会被忽略

### 问题修复

- **导出与 URI 文本渲染中的消息过滤**
  - 过滤 `developer` 角色消息
  - 过滤注入的上下文型 user 消息（如 AGENTS/instructions/environment 区块）
  - 降低导出结果中的提示词与上下文噪音

### 改进

- **测试覆盖**
  - 新增更完整的 CLI 测试（URI 解析、列表行为、消息过滤）
  - 新增 query 过滤与 Codex 导出过滤的针对性测试

## [0.4.0] - 2026-02-23

### 新增功能

- **URI 模式** - 通过 Agent Session URI 直接导出会话文本
  - 新命令: `agent-dump <uri>` (如 `opencode://session-id`)
  - 支持的 URI 协议: `opencode://`, `codex://`, `kimi://`, `claude://`
  - 直接将格式化的会话文本渲染到终端
  - 适用于快速查看会话内容，无需导出到文件
- **Agent Session URI 显示** - 在 CLI 列表和交互式选择器中显示 URI
  - 每个会话现在显示其唯一的 URI，便于引用
  - 支持复制粘贴格式，方便在 URI 模式中使用
- **开发命令** - 新增 `just isok` 命令，一键运行 lint、check 和 test

### 问题修复

- **会话列表中断处理** - 正确处理退出和中断信号
  - `display_sessions_list` 返回布尔值指示用户是否退出
  - 将 `EOFError` 和 `KeyboardInterrupt` 作为退出信号处理

## [0.3.0] - 2026-02-23

### 破坏性变更

- **CLI 默认行为变更**：直接运行 `agent-dump` 现在显示帮助信息，而不是进入交互模式
  - 使用 `--interactive` 参数进入交互式选择模式
  - 仅使用 `--days N` 时自动启用列表模式

### 新增功能

- **列表模式支持分页** (`--list`)
  - 新增 `--page-size` 参数控制每页显示数量（默认：20）
  - 交互式分页，按 Enter 查看更多，输入 'q' 退出
- **交互模式时间分组**
  - 会话按时间分组：今天、昨天、本周、本月、更早
  - 时间组之间显示视觉分隔符，便于导航
- **大量会话警告**：当发现超过 100 个会话时显示警告，建议使用 `--days` 缩小范围

### 问题修复

- **`--days` 过滤在 `--list` 模式下现在正常工作**
  - 之前显示所有扫描的会话，忽略时间过滤
  - 现在根据指定的时间范围正确过滤会话
- **时区兼容性**：修复 naive 和 aware datetime 之间的比较错误
  - Claude Code 和 Codex 使用 UTC 时区感知的 datetime
  - OpenCode 和 Kimi 使用无时区的 datetime
  - 所有比较现在统一归一化为 UTC

### 改进

- 交互式 Agent 选择现在根据 `--days` 参数显示过滤后的会话数量
- 更好的用户体验，提供清晰的提示和导航说明

## [0.2.0] - 2026-02-22

### 新增功能

- 多 Agent 支持的扩展架构
  - 新增 `BaseAgent` 抽象类和 `Session` 数据模型
  - 实现 OpenCode、Codex、Kimi 和 Claude Code 的 Agent
  - 新增 `AgentScanner` 用于发现可用 Agent 和会话
  - 重构 CLI 以支持 Agent 选择和统一导出格式
- Claude Code 和 Codex 的智能会话标题提取
  - Claude Code: 优先使用 `sessions-index.json` 元数据中的标题
  - Codex: 优先使用全局状态 `thread-titles` 缓存中的标题
  - 两者: 当元数据不存在时回退到消息提取

### 变更

- 交互式选择库从 `inquirer` 更换为 `questionary`
- 使用 `agents/` 目录重新组织项目结构
- 移除旧的 `db.py` 和 `exporter.py` 模块，采用基于 Agent 的新架构
- 更新测试以适配新架构

### 改进

- 所有 Agent 的错误处理，添加 try-catch 块和描述性错误消息
- 标准化导入，统一使用 UTC 时区处理
- 修复 selector 模块中的键绑定安全检查
- 改进 Claude Code 内容列表格式的标题提取
- 所有 Agent 使用一致的文件打开模式

## [0.1.0] - 2025-02-21

### 新增功能

- 首次发布 agent-dump
- 支持 OpenCode 会话导出
- 使用 questionary 提供交互式会话选择
- 导出会话为 JSON 格式
- 具有多个选项的命令行界面
  - `--days` - 按最近天数过滤会话
  - `--agent` - 指定 AI 工具名称
  - `--output` - 自定义输出目录
  - `--list` - 仅列出会话而不导出
  - `--export` - 导出指定会话 ID
- 完整的会话数据导出，包括消息、工具调用和元数据
- 支持 `uv tool install` 和 `uvx` 运行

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
