# Pi Roam Provider 依据与边界

实现见 `crates/agent-dump-core/src/providers/pi_roam/`。

## 上游依据与存储结构

参照 `earendil-works/pi`（`apps/roam`、`packages/durable`、`packages/env`）：

- 实例数据目录：
  - macOS：`~/Library/Application Support/Pi/pis/<name>`（不读取 `XDG_*`）
  - Linux / POSIX：`${XDG_DATA_HOME:-~/.local/share}/pi/pis/<name>`（仅绝对路径生效）
  - Windows：`%LOCALAPPDATA%\Pi\pis\<name>`（缺省 `%USERPROFILE%\AppData\Local\Pi\pis\<name>`）
  - 环境变量覆盖：`PI_ROAM_DATA_DIR`（支持直接指向单个 `--dir` 实例目录，或指向包含多个 `<name>` 实例的 `pis` 目录）；保留本地开发回退目录 `data/pi-roam`。
- 元数据来自 `<instance>/server/store.sqlite`（`pi.sessions.store:pi.sessions.agents`、`pi.sessions.store:pi.sessions.conversations`、`pi.sessions.store:pi.sessions.settings`、`pi.things.store:pi.things.workspaces`），对话正文来自 `<instance>/workers/<session_id>/store.sqlite`（`pi.harness.durable:conversations`、`pi.harness.durable:entries`）。
- 不依赖派生 FTS 索引 `server/search.sqlite`，严守只读 SQLite 访问（含 WAL 变更追踪）。

## 解析规则与子代理约定

- **主会话与子代理会话**：主会话 URI 为 `pi-roam://<session_id>`（读取 `Agents.main` 对话并沿 `parent` 链补齐主对话分支祖先）；子代理会话作为独立子会话发现，URI 为 `pi-roam://<session_id>.<conversation_id>`，在 `parent_session_id` 中记录主会话 ID。
- **Fork 子代理去重**：Fork 出的子代理仅读取自身 `conversation_id` 的 entries（与 Pi Roam 的 `pi.usage` 和 `pi.search` 语义一致），避免在 `--stats` 和 `--search` 中重复计入主对话前缀与用量。
- **父会话关联**：主会话 `subtargets` 列出所有非空子代理 ID；`pi__subagents__tools__*` 直接调用与 `codemode` 嵌套调用均提取 `subagent_id` 与 `nickname`（单目标轮次同时回填 `message.subagent_id`，并行多目标轮次仅标在各 `ToolPart` 上）；子代理回报主对话的 `pi.harness.input`（`author.kind == "subagent"`）同样保留 `subagent_id` 与 `nickname`。
- **正文清洗**：`pi.harness.input` 按位置剥离 `<sender/>`、可选 chat digest 和尾部 mention 展开块（对齐 `saidParts`）；`pi.tool-result` 存在 `data.diagnostics` 时剥离尾部渲染诊断文本块；`pi.compaction` 剥离 `<summary>` 包装壳；跳过无消息的空会话与 `pi.system`；归档会话默认保留。
- 不支持 `raw` 导出（SQLite 来源，与其他库型 Provider 一致）。
