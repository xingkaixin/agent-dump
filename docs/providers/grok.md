# Grok Provider 依据与差异

实现见 `crates/agent-dump-core/src/providers/grok/`，参照 CodeSesh `agents/grok.rs`。

## 语义与刻意差异

- `rewind_marker` 撤销正文消息，但会话 token 与费用仍汇总全部 `turn_completed`（与 CodeSesh 一致）。
- 缺少 `agentTimestampMs` / `timestamp` 的记录回退到会话创建时间并标记 `inferred_time`，Collect 排除这类消息。
- 不估算费用（只用记录的 `costUsdTicks`），不输出 per-model 用量、父会话引用、smart tags 与 file activity。
- 列表消息数与清理后的正文消息数一致（CodeSesh 列表为近似值）；标题按 100 个 Unicode 字符截断（非 UTF-16）。
- `raw` 导出返回源 `updates.jsonl` 文件（`RawExport::File`）。
