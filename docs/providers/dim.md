# Dim Provider 依据与边界

实现见 `crates/agent-dump-core/src/providers/dim/`，离线 HTML 与终端 TUI 工具可视化见 `crates/agent-dump-core/src/output/dim_tools.rs`。

## 上游依据与存储结构

参照 `arcships/dim`（`dim-cli` 渠道路径解析、`dim-app-server` SQLite timeline 存储与 `dim-agent-types` 事件契约）：

- 默认同时发现全部三个 Rust 渠道数据目录中的 `rust/dimcode.sqlite`：
  - `~/.dimcode/rust/dimcode.sqlite`（stable / beta）
  - `~/.dimcode-alpha/rust/dimcode.sqlite`（alpha，`dima`）
  - `~/.dimcode-nightly/rust/dimcode.sqlite`（nightly）
- 设置非空环境变量 `DIMCODE_HOME` 时，仅读取 `$DIMCODE_HOME/rust/dimcode.sqlite`（若直接指向 `dimcode.sqlite` 文件则直接读取该文件），不扫描其他渠道目录。
- 始终以只读模式打开（`SQLITE_OPEN_READ_ONLY` + `PRAGMA query_only = ON` + 5 秒 `busy_timeout` + 只读事务），追踪 `-wal` 变更；兼容不同存储版本（如 schema v68 与 v75），不依赖 `archived_at_ms` 等可选列，默认保留归档会话。
- 同 `session_id` 出现在多个渠道库时，按较新的 `updated_at` 去重（相同时按数据库路径字典序稳定决胜）。

## 解析规则、用量与工具可视化

- **时间线解码与分支**：同时解码 `timeline_events.body` 的 `encoding: "event"`（单条事件）与 `encoding: "output"`（流式 `step/text`、`step/thinking` 批次），默认读取 `main` 分支（无 `main` 时回退首个分支）。跳过没有可见消息和用量的空会话。
- **正文与标题清洗**：跳过仅含运行时 `blocks`（无 `user` 字段）的 `input/message`，剥离用户消息末尾的 `<dim-*>` 运行时上下文块（`<dim-hooks>`、`<dim-thread>` 等）与 T3 Code ACP 包装标签；被截断在包装标签处的自动标题优先回退到清洗后的首条用户消息。
- **消息、工具与子代理**：按 `request_id` 聚合助手消息；`step/tool-use` 与 `step/tool-call` 按 `call_id` 去重，`step/model-content` 仅在无流式文本/思考时作为回退；`step/tool-result` 将 `structuredContent`、`effects`、`backgroundTask` 写入工具 `metadata`，并在离线 HTML（`--format html`）和终端阅读器（`browse`）中提供针对 `exec`/`exec_stop`、`read`/`write`/`edit`（结构化 diff）、`grep`/`glob`、`ask_user`、`run_js`、`todo_write`、`agent`、`wait`、`request_resource_access` 等工具的可视化展示；`providers` 表仅读取 `displayName`，不读取凭据。
- **会话树与用量**：`agent_sessions.leader_session_id` 写入子会话 `parent_session_id` 并汇入父会话 `subtargets`，单目标 `agent` 工具回填 `tool.subagent_id` 与 `message.subagent_id`。Dim（Aimux）的 `promptTokens` 包含缓存读写、`completionTokens` 包含 `reasoningTokens`，消息级拆分为 `output = completionTokens - reasoningTokens` 以避免重复计入；正值 USD `usage.cost` 记为已记录费用，非 USD 币种不换算、不估算费用。
- 不支持 `raw` 导出（SQLite 来源，与其他库型 Provider 一致）。
