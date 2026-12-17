# Grok Provider 依据与差异

实现见 `crates/agent-dump-core/src/providers/grok/`，参照 CodeSesh `agents/grok.rs`。

## 语义与刻意差异

- `rewind_marker` 撤销正文消息，但会话 token 与费用仍汇总全部 `turn_completed`。
- 缺少 `agentTimestampMs` 时依次回退到 `timestamp_us`（毫秒精度）和 `timestamp`（支持浮点秒），均缺失时回退到会话创建时间并标记 `inferred_time`，Collect 排除这类消息。
- 后端搜索工具（`rawInput.variant` 为 `XSearch` / `WebSearch`）规范化为 `x_search` / `web_search`，并在 `tool_call_update` 提供查询信息时更新标题。
- 父会话从存活的 `subagent_spawned` 事件提取 `subtargets` 并关联到对应的 `spawn_subagent` 工具调用；`session_kind: "subagent"` 子会话在读取时通过同源父会话反向关联 `parent_session_id`（忽略无 `summary.json` 的孤立 `updates.jsonl`）。
- 不估算费用（只用记录的 `costUsdTicks`），不输出 per-model 用量、smart tags 与 file activity。
- 列表消息数与清理后的正文消息数一致（CodeSesh 列表为近似值）；标题按 100 个 Unicode 字符截断（非 UTF-16）。
- `raw` 导出返回源 `updates.jsonl` 文件（`RawExport::File`）。
