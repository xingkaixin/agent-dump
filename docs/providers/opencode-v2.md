# OpenCode 2.x Provider 依据与迁移语义

实现见 `crates/agent-dump-core/src/providers/sqlite/`。

## 上游基线

核对 OpenCode `v2` 分支 `2.0.15`（提交 `88a9688c9c44ada8e01c4c7cad3ae92f54027aba`）：`session_v2`、`session_message` 与 `v1-migration.bun.ts`，并兼容 2.4+ 拆分出的 `session_part` 表（按 `ordinal` 读取助手消息分片，缺失时回退到 `session_message.data.content`）。

## 迁移期权威数据源规则

- 以表结构识别版本，不用会话 `version` 字符串（迁移会话可能保留旧字符串）。
- 新旧表共存且 `kv` 中 `migration.v1-v2` 的 `phase == completed` 时只读 V2；未完成时以 `cursor` 为界补入 ID 小于 `cursor` 且不在 V2 中的旧会话。ID 不小于 `cursor` 却不在 V2 中的会话属于已在 V2 删除，绝不从旧表复活。
- 去重先于时间窗口判断，防止窗口外 V2 会话的旧副本复活；不读取未投递的 `session_inbox`/`session_pending`，不模拟 UI 暂存 revert。
- `raw` 导出沿用本项目 `.raw.json` 标准化 JSON 语义（`RawExport::Session`），不是数据库备份或 OpenCode import 文件。
