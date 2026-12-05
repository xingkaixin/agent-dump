# Antigravity CLI Provider 依据与差异

实现见 `crates/agent-dump-core/src/providers/antigravity_cli/`。

## 上游依据与限制

- 参照 CodeSesh `1265b0586e45148b67992523cb66221750580df8`（`crates/codesesh-core/src/agents/antigravity_cli.rs`）及本地数据库核对；上游无公开 Protobuf schema 保证。
- 不读取 Antigravity IDE 的 `.gemini/antigravity/conversations/*.pb`，也不打开 T3 应用主数据库。
- 非空 `AGY_CONVERSATIONS_DIR` 显式关闭 T3 隔离 ACP 实例的自动发现。

## 与 CodeSesh 的刻意差异

- 不估算费用、不输出按模型分布或父会话公开字段（父会话 ID 仅用于多工作区继承与子会话 `agent_name` 标题回退）。
- 缺少原生创建时间的步骤标记 `inferred_time`，Collect 排除这类消息（CodeSesh 直接用回退时间）。
- 不支持 `raw` 导出（SQLite 来源，与其他桌面/库型 Provider 一致）；保留本地开发回退目录 `data/antigravity-cli/conversations`。
