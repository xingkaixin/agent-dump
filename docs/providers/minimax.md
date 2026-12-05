# MiniMax Code Provider 依据与边界

实现见 `crates/agent-dump-core/src/providers/desktop/minimax.rs`。

## 上游基线

核对 MiniMax Code `0.4.12`（提交 `81b666a10bb1bd097633b373679dbf399278b8d3`）：`local_runtime_sessions`（`columnar_version = 3`）、`local_runtime_message_rows`、`local_runtime_token_usage` 与 `local_runtime_message_row_migrations`。同版本号的官方 npm 包不保证与源码完全一致。

## 非显然约束

- 严禁调用上游运行时或触发惰性迁移；若无迁移 marker 且旧 `display_messages_json` 非空，报告需由 MiniMax Code 完成迁移，不代写 marker。
- 仅读取当前 SQLite 已落盘的展示消息行，不读旧 OpenCode 库、ledger/snapshot、模型 `messages.jsonl` 或附件实体，不恢复 rewind 删除的消息，不扫描多 profile。
- `user` 正文以 `<permission-response>` 开头时归为 `custom` 角色，避免权限响应混入用户需求；不支持 `raw` 导出。
